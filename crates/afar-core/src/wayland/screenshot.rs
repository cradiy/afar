use std::{cell::RefCell, io};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{ButtonState, InputTime},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen,
            element::{
                Element, Id, Kind, RenderElement,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
            gles::{GlesRenderer, GlesTexture},
            pixman::PixmanRenderer,
            utils::{CommitCounter, DamageSet, OpaqueRegions},
        },
    },
    input::pointer::{
        AxisFrame, ButtonEvent, CursorIcon, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    output::WeakOutput,
    reexports::wayland_server::Resource,
    utils::{
        Buffer as BufferCoord, Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Scale, Size,
        Transform, user_data::UserDataMap,
    },
};

use crate::composition::{OutputCompositor, OutputGeometry};

use super::{
    CursorImage, InputActivity, SceneElement, State, WaylandServer, WindowId, WlSurface,
    appearance::AppearanceRenderer,
    background::OverlayBlur,
    overlay::{self, Overlay, OverlayGeometry},
    text::LabelCache,
};

const DESKTOP_CLEAR: Color32F = Color32F::new(0.055, 0.06, 0.07, 1.0);
const MAX_CAPTURE_DIMENSION: f64 = 16384.0;
const HUD_SEGMENTS: [(&str, &str); 3] = [
    ("Drag", "Select area"),
    ("Enter", "Full screen"),
    ("Esc", "Cancel"),
];

/// Target to capture as a PNG screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenshotTarget {
    Output(WeakOutput),
    Region(Rectangle<i32, Logical>),
    Window(WindowId),
}

struct CaptureGeometry {
    output: Option<WeakOutput>,
    origin: Point<i32, Logical>,
    scale: f64,
    size: Size<i32, Physical>,
}

struct WindowCapturePlan {
    surface: super::ObjectId,
    scale: f64,
    size: Size<i32, Physical>,
    surface_location: Point<f64, Physical>,
    titlebar_height: i32,
}

/// Encoded PNG screenshot and its physical pixel dimensions.
#[derive(Debug, Clone)]
pub struct CapturedScreenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Static snapshot of one output rendered while interactive screenshot selection
/// is active so live client updates do not alter the scene under the overlay.
pub struct FrozenFrameElement<R: AppearanceRenderer> {
    id: Id,
    commit: CommitCounter,
    src: Rectangle<f64, BufferCoord>,
    geometry: Rectangle<i32, Physical>,
    inner: MemoryRenderBufferRenderElement<R>,
}

impl<R: AppearanceRenderer> Element for FrozenFrameElement<R> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.src
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry.size)])
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry.size)])
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R> RenderElement<R> for FrozenFrameElement<R>
where
    R: AppearanceRenderer,
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.inner
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }
}

struct FrozenOutput {
    output: WeakOutput,
    origin: Point<i32, Logical>,
    scale: f64,
    size: Size<i32, Physical>,
    argb: Vec<u8>,
    buffer: MemoryRenderBuffer,
    id: Id,
    commit: CommitCounter,
}

impl FrozenOutput {
    fn geometry_in(&self, origin: Point<i32, Logical>, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let loc = (self.origin - origin)
            .to_f64()
            .to_physical(scale)
            .to_i32_round();
        let size = if (scale.x - self.scale).abs() < 1e-6 && (scale.y - self.scale).abs() < 1e-6 {
            self.size
        } else {
            self.size
                .to_f64()
                .to_logical(self.scale)
                .to_physical(scale)
                .to_i32_round()
        };
        Rectangle::new(loc, size)
    }

    fn element<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        geometry: Rectangle<i32, Physical>,
    ) -> Result<FrozenFrameElement<R>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let size_f = (f64::from(self.size.w), f64::from(self.size.h));
        let inner = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            geometry.loc.to_f64(),
            &self.buffer,
            Some(1.0),
            Some(Rectangle::<f64, Logical>::from_size(size_f.into())),
            None,
            Kind::Unspecified,
        )?;
        Ok(FrozenFrameElement {
            id: self.id.clone(),
            commit: self.commit,
            src: Rectangle::<f64, BufferCoord>::from_size(size_f.into()),
            geometry,
            inner,
        })
    }
}

struct FrozenScreenshot {
    outputs: Vec<FrozenOutput>,
}

impl FrozenScreenshot {
    fn elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<Option<Vec<SceneElement<R>>>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        match output {
            Some(target) => {
                let Some(entry) = self.outputs.iter().find(|entry| entry.output == *target) else {
                    return Ok(None);
                };
                let element = entry.element(renderer, entry.geometry_in(origin, scale))?;
                Ok(Some(vec![SceneElement::Frozen(element)]))
            }
            None => {
                let mut elements = Vec::with_capacity(self.outputs.len());
                for entry in &self.outputs {
                    let element = entry.element(renderer, entry.geometry_in(origin, scale))?;
                    elements.push(SceneElement::Frozen(element));
                }
                Ok(Some(elements))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveSelection {
    cursor: Point<f64, Logical>,
    drag: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
}

impl ActiveSelection {
    fn region(&self) -> Option<Rectangle<i32, Logical>> {
        let (start, end) = self.drag?;
        let x0 = start.x.min(end.x).floor();
        let y0 = start.y.min(end.y).floor();
        let x1 = start.x.max(end.x).ceil();
        let y1 = start.y.max(end.y).ceil();
        let w = (x1 - x0) as i32;
        let h = (y1 - y0) as i32;
        (w >= 2 && h >= 2).then(|| Rectangle::new((x0 as i32, y0 as i32).into(), (w, h).into()))
    }
}

pub(super) struct ScreenshotState {
    active: Option<ActiveSelection>,
    freeze_pending: bool,
    frozen: Option<FrozenScreenshot>,
    pending: Option<ScreenshotTarget>,
    pending_frozen: Option<FrozenScreenshot>,
    scrim_ids: [Id; 4],
    crosshair_ids: [Id; 4],
    border_inner_id: Id,
    border_outer_id: Id,
    bracket_ids: [Id; 8],
    badge_bg_id: Id,
    badge_border_id: Id,
    badge_shadow_id: Id,
    badge_dot_id: Id,
    badge_blur: OverlayBlur,
    hud_key_bg_ids: [Id; 3],
    hud_key_border_ids: [Id; 3],
    hud_sep_ids: [Id; 2],
    revision: CommitCounter,
    badge_label: RefCell<LabelCache>,
    hud_key_labels: RefCell<[LabelCache; 3]>,
    hud_desc_labels: RefCell<[LabelCache; 3]>,
}

impl Default for ScreenshotState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenshotState {
    pub(super) fn new() -> Self {
        Self {
            active: None,
            freeze_pending: false,
            frozen: None,
            pending: None,
            pending_frozen: None,
            scrim_ids: std::array::from_fn(|_| Id::new()),
            crosshair_ids: std::array::from_fn(|_| Id::new()),
            border_inner_id: Id::new(),
            border_outer_id: Id::new(),
            bracket_ids: std::array::from_fn(|_| Id::new()),
            badge_bg_id: Id::new(),
            badge_border_id: Id::new(),
            badge_shadow_id: Id::new(),
            badge_dot_id: Id::new(),
            badge_blur: OverlayBlur::default(),
            hud_key_bg_ids: std::array::from_fn(|_| Id::new()),
            hud_key_border_ids: std::array::from_fn(|_| Id::new()),
            hud_sep_ids: std::array::from_fn(|_| Id::new()),
            revision: CommitCounter::default(),
            badge_label: RefCell::new(LabelCache::default()),
            hud_key_labels: RefCell::new(std::array::from_fn(|_| LabelCache::default())),
            hud_desc_labels: RefCell::new(std::array::from_fn(|_| LabelCache::default())),
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn clear_active(&mut self) -> bool {
        self.freeze_pending = false;
        self.frozen = None;
        let was_active = self.active.take().is_some();
        if was_active {
            self.revision.increment();
        }
        was_active
    }

    pub(super) fn clear_pending_frozen(&mut self) {
        self.pending_frozen = None;
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending = None;
        self.pending_frozen = None;
    }
}

struct ScreenshotGrab {
    start: GrabStartData<State>,
}

impl PointerGrab<State> for ScreenshotGrab {
    // Must not access `data.pointer` or `data.scene_hit` while Smithay holds
    // the pointer mutex.
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        if let Some(active) = &mut data.screenshot.active
            && active.cursor != event.location
        {
            active.cursor = event.location;
            if let Some((_, current)) = &mut active.drag {
                *current = event.location;
            }
            data.screenshot.revision.increment();
            data.output_update = true;
        }
        handle.motion(data, None, event);
    }

    fn relative_motion(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        _: &RelativeMotionEvent,
    ) {
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;

        match (event.button, event.state) {
            (BTN_LEFT, ButtonState::Pressed) => {
                if let Some(active) = &mut data.screenshot.active {
                    active.drag = Some((active.cursor, active.cursor));
                    data.screenshot.revision.increment();
                    data.output_update = true;
                }
            }
            (BTN_LEFT, ButtonState::Released) => {
                let selected = data
                    .screenshot
                    .active
                    .as_ref()
                    .and_then(ActiveSelection::region);
                if let Some(rect) = selected {
                    data.screenshot.pending_frozen = data.screenshot.frozen.take();
                    data.screenshot.pending = Some(ScreenshotTarget::Region(rect));
                    data.screenshot.clear_active();
                    data.output_update = true;
                    handle.unset_grab(self, data, event.serial, event.time, false);
                } else if let Some(active) = &mut data.screenshot.active
                    && active.drag.take().is_some()
                {
                    data.screenshot.revision.increment();
                    data.output_update = true;
                }
            }
            (BTN_RIGHT, ButtonState::Pressed) => {
                data.screenshot.clear_active();
                data.output_update = true;
                handle.unset_grab(self, data, event.serial, event.time, false);
            }
            _ => {}
        }
    }

    fn axis(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: AxisFrame) {}

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }

    fn unset(&mut self, data: &mut State) {
        if data.screenshot.clear_active() {
            data.output_update = true;
        }
    }

    fn gesture_swipe_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeEndEvent,
    ) {
    }
    fn gesture_pinch_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchEndEvent,
    ) {
    }
    fn gesture_hold_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldEndEvent,
    ) {
    }
}

impl State {
    pub(super) fn screenshot_cursor(&self) -> Option<&'static CursorImage> {
        (self.screenshot.is_active() && !self.session_lock.active())
            .then_some(&CursorImage::Named(CursorIcon::Crosshair))
    }

    pub(super) fn active_output_identity(&self) -> Option<WeakOutput> {
        if self.pointer_present {
            let cursor = self.pointer.current_location();
            if let Some(output) = self
                .outputs
                .iter()
                .find(|entry| entry.configuration.bounds().contains(cursor))
            {
                return Some(output.output.downgrade());
            }
        }
        self.keyboard_focus
            .as_ref()
            .and_then(|owner| self.scene_owner_output(owner))
            .map(|output| output.output.downgrade())
            .or_else(|| {
                self.outputs
                    .focused()
                    .map(|output| output.output.downgrade())
            })
    }

    pub(super) fn cancel_screenshot(&mut self) -> bool {
        let was_active = self.screenshot.clear_active();
        if was_active {
            self.pointer.clone().unset_grab(
                self,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
            );
            self.output_update = true;
        }
        was_active
    }
}

impl WaylandServer {
    /// Whether interactive region screenshot selection is active.
    pub fn screenshot_active(&self) -> bool {
        self.state.screenshot.is_active()
    }

    /// Starts interactive region screenshot selection with a crosshair pointer grab.
    pub fn begin_screenshot_selection(&mut self) -> bool {
        if self.state.input_activity != InputActivity::Enabled
            || self.session_locked()
            || self.state.outputs.is_empty()
            || self.state.interaction.is_some()
            || self.state.data_device.drag.is_some()
            || self.state.screenshot.is_active()
        {
            return false;
        }
        self.state.release_pointer_buttons(InputTime::now());
        let cursor = if self.state.pointer_present {
            self.state.pointer.current_location()
        } else {
            let bounds = self
                .state
                .active_output_identity()
                .and_then(|id| self.state.outputs.get(&id))
                .expect("at least one active output exists")
                .configuration
                .bounds();
            Point::from((
                bounds.loc.x + bounds.size.w * 0.5,
                bounds.loc.y + bounds.size.h * 0.5,
            ))
        };
        self.state.screenshot.frozen = None;
        self.state.screenshot.freeze_pending = true;
        self.state.screenshot.active = Some(ActiveSelection { cursor, drag: None });
        self.state.screenshot.revision.increment();
        self.state.output_update = true;
        let pointer = self.state.pointer.clone();
        pointer.set_grab(
            &mut self.state,
            ScreenshotGrab {
                start: GrabStartData {
                    focus: None,
                    button: 0,
                    location: cursor,
                },
            },
            SERIAL_COUNTER.next_serial(),
            Focus::Clear,
        );
        true
    }

    /// Confirms the current screenshot selection: captures the dragged region if
    /// valid, otherwise falls back to capturing the active output fullscreen.
    pub fn confirm_screenshot_selection(&mut self) -> bool {
        let Some(active) = self.state.screenshot.active else {
            return false;
        };
        let target = if let Some(rect) = active.region() {
            ScreenshotTarget::Region(rect)
        } else if let Some(output) = self.state.active_output_identity() {
            ScreenshotTarget::Output(output)
        } else {
            self.cancel_screenshot_selection();
            return false;
        };
        self.state.screenshot.pending_frozen = self.state.screenshot.frozen.take();
        self.state.screenshot.pending = Some(target);
        self.cancel_screenshot_selection();
        true
    }

    /// Cancels interactive screenshot selection without queueing a capture.
    pub fn cancel_screenshot_selection(&mut self) -> bool {
        if !self.state.cancel_screenshot() {
            return false;
        }
        let now = InputTime::now();
        self.state.release_pointer_buttons(now);
        self.state.refresh_pointer(now);
        true
    }

    /// Queues a fullscreen capture of `output` (or the active output when `None`).
    pub fn request_screen_screenshot(&mut self, output: Option<WeakOutput>) -> bool {
        if self.session_locked() || self.state.outputs.is_empty() {
            return false;
        }
        let Some(target) = output
            .filter(|id| self.state.outputs.get(id).is_some())
            .or_else(|| self.state.active_output_identity())
        else {
            return false;
        };
        if self.state.screenshot.is_active() {
            self.cancel_screenshot_selection();
        }
        self.state.screenshot.pending_frozen = None;
        self.state.screenshot.pending = Some(ScreenshotTarget::Output(target));
        true
    }

    /// Queues an offscreen capture of `id` (or the focused window when `None`).
    pub fn request_window_screenshot(&mut self, id: Option<&WindowId>) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some(target) = id.cloned().or_else(|| self.keyboard_focus().cloned()) else {
            return false;
        };
        let Some(window) = self.window(&target) else {
            return false;
        };
        if !window.mapped
            || window.is_minimized()
            || !window.surface().is_alive()
            || window
                .geometry()
                .is_none_or(|geo| geo.size.w <= 0 || geo.size.h <= 0)
        {
            return false;
        }
        if self.state.screenshot.is_active() {
            self.cancel_screenshot_selection();
        }
        self.state.screenshot.pending_frozen = None;
        self.state.screenshot.pending = Some(ScreenshotTarget::Window(target));
        true
    }

    /// Whether an active interactive screenshot selection needs its initial frozen snapshot.
    pub fn screenshot_needs_freeze(&self) -> bool {
        self.state.screenshot.is_active()
            && self.state.screenshot.freeze_pending
            && !self.session_locked()
    }

    /// Captures a frozen snapshot of all active outputs using Pixman so interactive
    /// selection renders over a static desktop until confirmed or cancelled.
    pub fn freeze_screenshot(&mut self) -> io::Result<()> {
        if !self.screenshot_needs_freeze() {
            return Ok(());
        }
        let mut renderer = PixmanRenderer::new().map_err(io::Error::other)?;
        self.freeze_screenshot_with_renderer(&mut renderer)
    }

    /// Captures a frozen snapshot of all active outputs using GLES so interactive
    /// selection renders over a static desktop until confirmed or cancelled.
    pub fn freeze_screenshot_gles(&mut self, renderer: &mut GlesRenderer) -> io::Result<()> {
        if !self.screenshot_needs_freeze() {
            return Ok(());
        }
        self.prepare_dmabuf_imports(renderer)
            .map_err(io::Error::other)?;
        self.freeze_screenshot_with_renderer::<GlesRenderer, GlesTexture>(renderer)
    }

    fn freeze_screenshot_with_renderer<R, T>(&mut self, renderer: &mut R) -> io::Result<()>
    where
        R: AppearanceRenderer + Offscreen<T> + ExportMem + Bind<T>,
        R::TextureId: Send + Clone + 'static,
        R::Error: std::error::Error + Send + Sync + 'static,
        smithay::backend::renderer::damage::Error<R::Error>: std::error::Error + Send + Sync + 'static,
    {
        self.state.screenshot.freeze_pending = false;
        if !self.state.screenshot.is_active() || self.session_locked() {
            return Ok(());
        }
        let outputs: Vec<_> = self
            .state
            .outputs
            .iter()
            .filter_map(|entry| {
                let config = entry.configuration;
                let size = config.oriented_size();
                (size.w > 0 && size.h > 0).then(|| (entry.output.downgrade(), config, size))
            })
            .collect();
        if outputs.is_empty() {
            return Ok(());
        }
        let paused_selection = self.state.screenshot.active.take();
        let _ = self.state.screenshot.frozen.take();
        let mut frozen_outputs = Vec::with_capacity(outputs.len());
        let result = (|| -> io::Result<()> {
            for (identity, config, size) in outputs {
                let elements = self
                    .scene_render_elements_for_target(
                        renderer,
                        Some(&identity),
                        config.location,
                        config.scale.into(),
                        false,
                        super::RenderTarget::Screenshot,
                    )
                    .map_err(io::Error::other)?;
                let argb = render_scene_argb::<R, T>(
                    renderer,
                    size,
                    config.scale,
                    DESKTOP_CLEAR,
                    &elements,
                )?;
                let buffer = MemoryRenderBuffer::from_slice(
                    &argb,
                    Fourcc::Argb8888,
                    (size.w, size.h),
                    1,
                    Transform::Normal,
                    None,
                );
                frozen_outputs.push(FrozenOutput {
                    output: identity,
                    origin: config.location,
                    scale: config.scale,
                    size,
                    argb,
                    buffer,
                    id: Id::new(),
                    commit: CommitCounter::default(),
                });
            }
            Ok(())
        })();
        self.state.screenshot.active = paused_selection;
        result?;
        self.state.screenshot.frozen =
            (!frozen_outputs.is_empty()).then_some(FrozenScreenshot {
                outputs: frozen_outputs,
            });
        self.state.screenshot.revision.increment();
        self.state.output_update = true;
        Ok(())
    }

    pub(super) fn frozen_screenshot_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<Option<Vec<SceneElement<R>>>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let Some(frozen) = self.state.screenshot.frozen.as_ref() else {
            return Ok(None);
        };
        frozen.elements(renderer, output, origin, scale)
    }

    /// Consumes the next queued screenshot request.
    pub fn take_screenshot_request(&mut self) -> Option<ScreenshotTarget> {
        self.state.screenshot.pending.take()
    }

    /// Renders `target` offscreen using Pixman (headless / software tests) without
    /// cursor or screenshot UI elements and returns PNG bytes.
    pub fn capture_screenshot_png(
        &mut self,
        target: &ScreenshotTarget,
    ) -> io::Result<CapturedScreenshot> {
        let mut renderer = PixmanRenderer::new().map_err(io::Error::other)?;
        self.capture_screenshot_with_renderer(&mut renderer, target)
    }

    /// Renders `target` offscreen using GLES without cursor or screenshot UI
    /// elements and returns PNG bytes.
    pub fn capture_screenshot_png_gles(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &ScreenshotTarget,
    ) -> io::Result<CapturedScreenshot> {
        self.prepare_dmabuf_imports(renderer)
            .map_err(io::Error::other)?;
        self.capture_screenshot_with_renderer::<GlesRenderer, GlesTexture>(renderer, target)
    }

    pub(super) fn capture_screenshot_with_renderer<R, T>(
        &mut self,
        renderer: &mut R,
        target: &ScreenshotTarget,
    ) -> io::Result<CapturedScreenshot>
    where
        R: AppearanceRenderer + Offscreen<T> + ExportMem + Bind<T>,
        R::TextureId: Send + Clone + 'static,
        R::Error: std::error::Error + Send + Sync + 'static,
        smithay::backend::renderer::damage::Error<R::Error>: std::error::Error + Send + Sync + 'static,
    {
        if self.session_locked() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Cannot capture screenshot while session is locked",
            ));
        }

        let frozen = match target {
            ScreenshotTarget::Window(_) => None,
            ScreenshotTarget::Output(_) | ScreenshotTarget::Region(_) => {
                self.state.screenshot.pending_frozen.take()
            }
        };

        let (capture_size, capture_scale, clear_color, elements) = match target {
            ScreenshotTarget::Window(id) => {
                let plan = self.resolve_window_capture(id)?;
                plan.size
                    .w
                    .checked_mul(plan.size.h)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "Screenshot dimensions overflow")
                    })?;
                let mut elements = Vec::new();
                let window = self.window(id).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "Target window is no longer mapped")
                })?;
                if self
                    .state
                    .window_blocked_for(window, super::RenderTarget::Screenshot)
                {
                    elements.push(
                        smithay::backend::renderer::element::solid::SolidColorRenderElement::new(
                            window.block_out_id.clone(),
                            Rectangle::from_size(plan.size),
                            CommitCounter::default(),
                            [0.0, 0.0, 0.0, 1.0],
                            Kind::Unspecified,
                        )
                        .into(),
                    );
                } else {
                    if plan.titlebar_height > 0
                        && let Some(titlebar) = self
                            .state
                            .window_titlebar_element(
                                renderer,
                                window,
                                super::titlebar::TitlebarRenderParams {
                                    location: (0.0, 0.0).into(),
                                    resize: Scale::from(1.0),
                                    scale: Scale::from(plan.scale),
                                    opacity: 1.0,
                                    corner_radius: self.state.appearance.corner_radius,
                                },
                            )
                            .map_err(io::Error::other)?
                    {
                        elements.push(SceneElement::Decoration(titlebar));
                    }
                    elements.extend(
                        self.surface_tree_render_elements(
                            &plan.surface,
                            renderer,
                            plan.surface_location,
                            plan.scale.into(),
                        )
                        .map_err(io::Error::other)?
                        .into_iter()
                        .map(SceneElement::Surface),
                    );
                }
                (plan.size, plan.scale, Color32F::TRANSPARENT, elements)
            }
            ScreenshotTarget::Output(_) | ScreenshotTarget::Region(_) => {
                let capture = match target {
                    ScreenshotTarget::Output(identity) => {
                        if let Some(entry) = frozen
                            .as_ref()
                            .and_then(|snapshot| snapshot.outputs.iter().find(|o| o.output == *identity))
                        {
                            return encode_argb_png(
                                &entry.argb,
                                entry.size.w as u32,
                                entry.size.h as u32,
                            );
                        }
                        let entry = self.state.outputs.get(identity).ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "Target output is no longer active",
                            )
                        })?;
                        let config = entry.configuration;
                        let size = config.oriented_size();
                        if size.w <= 0 || size.h <= 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "Output has zero size",
                            ));
                        }
                        CaptureGeometry {
                            output: Some(identity.clone()),
                            origin: config.location,
                            scale: config.scale,
                            size,
                        }
                    }
                    ScreenshotTarget::Region(rect) => self.resolve_region_capture(*rect)?,
                    ScreenshotTarget::Window(_) => unreachable!(),
                };

                capture
                    .size
                    .w
                    .checked_mul(capture.size.h)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "Screenshot dimensions overflow")
                    })?;

                let elements = if let Some(snapshot) = frozen.as_ref() {
                    snapshot
                        .elements(renderer, None, capture.origin, capture.scale.into())
                        .map_err(io::Error::other)?
                        .unwrap_or_default()
                } else {
                    let paused_selection = self.state.screenshot.active.take();
                    let paused_frozen = self.state.screenshot.frozen.take();
                    let elements_result = self.scene_render_elements_for_target(
                        renderer,
                        capture.output.as_ref(),
                        capture.origin,
                        capture.scale.into(),
                        false,
                        super::RenderTarget::Screenshot,
                    );
                    self.state.screenshot.frozen = paused_frozen;
                    self.state.screenshot.active = paused_selection;
                    elements_result.map_err(io::Error::other)?
                };
                (capture.size, capture.scale, DESKTOP_CLEAR, elements)
            }
        };

        let argb =
            render_scene_argb::<R, T>(renderer, capture_size, capture_scale, clear_color, &elements)?;
        encode_argb_png(&argb, capture_size.w as u32, capture_size.h as u32)
    }

    fn resolve_window_capture(&self, id: &WindowId) -> io::Result<WindowCapturePlan> {
        let window = self.window(id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Target window is no longer mapped")
        })?;
        if !window.mapped || !window.surface().is_alive() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Target window is no longer mapped",
            ));
        }
        if window.is_minimized() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cannot capture a minimized window",
            ));
        }
        let geometry = window.geometry().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Target window has no committed buffer")
        })?;
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Target window has zero size",
            ));
        }
        let scale = self
            .state
            .window_output(window)
            .map(|output| output.configuration.scale)
            .or_else(|| {
                self.state
                    .agent_spaces
                    .configuration(window.space)
                    .map(|config| config.scale)
            })
            .unwrap_or(1.0);
        let size = geometry
            .size
            .to_f64()
            .to_physical(scale)
            .to_i32_ceil::<i32>();
        if size.w <= 0
            || size.h <= 0
            || f64::from(size.w) > MAX_CAPTURE_DIMENSION
            || f64::from(size.h) > MAX_CAPTURE_DIMENSION
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Target window screenshot exceeds maximum supported dimensions",
            ));
        }
        let surface_location = Point::<f64, Logical>::from((
            -f64::from(geometry.loc.x),
            f64::from(window.titlebar_height) - f64::from(geometry.loc.y),
        ))
        .to_physical(scale);
        Ok(WindowCapturePlan {
            surface: window.id.surface.clone(),
            scale,
            size,
            surface_location,
            titlebar_height: window.titlebar_height,
        })
    }

    fn resolve_region_capture(&self, rect: Rectangle<i32, Logical>) -> io::Result<CaptureGeometry> {
        if rect.size.w <= 0 || rect.size.h <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Screenshot region must have positive size",
            ));
        }
        let mut outputs = self.state.outputs.iter();
        let first = outputs.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "No active output to capture")
        })?;
        let first_bounds = first.configuration.bounds();
        let mut min_x = first_bounds.loc.x;
        let mut min_y = first_bounds.loc.y;
        let mut max_x = first_bounds.loc.x + first_bounds.size.w;
        let mut max_y = first_bounds.loc.y + first_bounds.size.h;
        for entry in outputs {
            let bounds = entry.configuration.bounds();
            min_x = min_x.min(bounds.loc.x);
            min_y = min_y.min(bounds.loc.y);
            max_x = max_x.max(bounds.loc.x + bounds.size.w);
            max_y = max_y.max(bounds.loc.y + bounds.size.h);
        }

        let rx0 = f64::from(rect.loc.x).max(min_x);
        let ry0 = f64::from(rect.loc.y).max(min_y);
        let rx1 = f64::from(rect.loc.x.saturating_add(rect.size.w)).min(max_x);
        let ry1 = f64::from(rect.loc.y.saturating_add(rect.size.h)).min(max_y);
        if rx1 <= rx0 || ry1 <= ry0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Screenshot region is outside all active outputs",
            ));
        }

        let clamped_f = Rectangle::new((rx0, ry0).into(), (rx1 - rx0, ry1 - ry0).into());
        let clamped_i = Rectangle::new(
            (rx0.floor() as i32, ry0.floor() as i32).into(),
            (
                (rx1.ceil() - rx0.floor()).max(1.0) as i32,
                (ry1.ceil() - ry0.floor()).max(1.0) as i32,
            )
                .into(),
        );

        let mut single_output = None;
        let mut max_scale = 0.0_f64;
        for entry in self.state.outputs.iter() {
            let bounds = entry.configuration.bounds();
            if rect_overlaps(clamped_f, bounds) {
                max_scale = max_scale.max(entry.configuration.scale);
                if single_output.is_none() && rect_contained_in(clamped_f, bounds) {
                    single_output = Some((entry.output.downgrade(), entry.configuration.scale));
                }
            }
        }
        if max_scale <= 0.0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Screenshot region does not overlap any active output",
            ));
        }

        let (render_output, scale) = match single_output {
            Some((id, scale)) => (Some(id), scale),
            None => (None, max_scale),
        };
        let phys_w = (f64::from(clamped_i.size.w) * scale)
            .round()
            .clamp(1.0, MAX_CAPTURE_DIMENSION) as i32;
        let phys_h = (f64::from(clamped_i.size.h) * scale)
            .round()
            .clamp(1.0, MAX_CAPTURE_DIMENSION) as i32;
        Ok(CaptureGeometry {
            output: render_output,
            origin: clamped_i.loc,
            scale,
            size: Size::from((phys_w, phys_h)),
        })
    }

    pub(super) fn screenshot_overlay_elements<R>(
        &self,
        renderer: &mut R,
        target: Option<super::OutputConfiguration>,
        output: Option<&WeakOutput>,
        geometry: OverlayGeometry,
        programs: Option<&R::Programs>,
        blur: Option<&R::BlurPrograms>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        if self.session_locked() {
            return Ok(Vec::new());
        }
        let Some(active) = self.state.screenshot.active else {
            return Ok(Vec::new());
        };
        let Some(programs) = programs else {
            return Ok(Vec::new());
        };
        let Some(output_rect) = target.map(|config| config.bounds()) else {
            return Ok(Vec::new());
        };

        let ss = &self.state.screenshot;
        let overlay = Overlay {
            programs,
            blur,
            output: geometry.output,
            revision: ss.revision,
            target: geometry.target,
        };
        let scrim_color = overlay::color([0.025, 0.032, 0.055, 1.0], 0.48);
        let panel_fill = if overlay.has_blur() {
            overlay::PANEL_GLASS
        } else {
            overlay::PANEL
        };
        let panel_shadow = overlay::color([0.01, 0.012, 0.025, 1.0], 0.34);
        let accent = overlay::accent_from(self.state.appearance);
        let mut elements = Vec::new();

        if let Some(sel) = active.region() {
            let sel_f = sel.to_f64();
            if let Some(vis) = intersect_rect_f64(sel_f, output_rect) {
                let badge_here = self.screenshot_badge_output(&sel_f) == output.cloned()
                    && output_rect.size.w >= 120.0
                    && output_rect.size.h >= 60.0;
                if badge_here {
                    let size_text = format!("{} \u{00d7} {}", sel.size.w, sel.size.h);
                    if let Some(label) = ss.badge_label.borrow_mut().render(
                        &size_text,
                        180,
                        24,
                        13.0,
                        geometry.scale,
                        [244, 246, 252, 255],
                    ) {
                        let label_size = label.logical_size();
                        let pad_x = 12.0;
                        let dot_size = 6.0;
                        let dot_gap = 7.0;
                        let pill_w = pad_x * 2.0 + dot_size + dot_gap + f64::from(label_size.w);
                        let pill_h = 28.0;
                        let margin = 10.0;
                        let pill_x = (sel_f.loc.x + (sel_f.size.w - pill_w) * 0.5).clamp(
                            output_rect.loc.x + margin,
                            (output_rect.loc.x + output_rect.size.w - pill_w - margin)
                                .max(output_rect.loc.x + margin),
                        );
                        let above_y = sel_f.loc.y - pill_h - margin;
                        let below_y = sel_f.loc.y + sel_f.size.h + margin;
                        let pill_y = if above_y >= output_rect.loc.y + margin {
                            above_y
                        } else if below_y + pill_h <= output_rect.loc.y + output_rect.size.h - margin
                        {
                            below_y
                        } else {
                            (sel_f.loc.y + margin).clamp(
                                output_rect.loc.y + margin,
                                (output_rect.loc.y + output_rect.size.h - pill_h - margin)
                                    .max(output_rect.loc.y + margin),
                            )
                        };
                        let pill_rect =
                            Rectangle::new((pill_x, pill_y).into(), (pill_w, pill_h).into());
                        let dot_rect = Rectangle::new(
                            (pill_x + pad_x, pill_y + (pill_h - dot_size) * 0.5).into(),
                            (dot_size, dot_size).into(),
                        );
                        let label_rect = Rectangle::new(
                            (
                                pill_x + pad_x + dot_size + dot_gap,
                                pill_y + (pill_h - f64::from(label_size.h)) * 0.5,
                            )
                                .into(),
                            label_size.to_f64(),
                        );
                        let label_phys = geometry.shape(label_rect, 0).rect.loc;
                        elements.push(label.element(renderer, label_phys, 1.0)?);
                        elements.push(overlay.fill(
                            &ss.badge_dot_id,
                            geometry.shape(dot_rect, 3),
                            overlay::color(accent, 0.98),
                        ));
                        let pill_shape = geometry.shape(pill_rect, 14);
                        elements.push(overlay.stroke(
                            &ss.badge_border_id,
                            pill_shape,
                            1.0,
                            overlay::color(overlay::OUTLINE, 1.0),
                        ));
                        elements.push(overlay.fill(&ss.badge_bg_id, pill_shape, panel_fill));
                        if let Some(blurred) = overlay.blur(&ss.badge_blur, pill_shape, 1.0) {
                            elements.push(blurred);
                        }
                        let mut shadow_rect = pill_rect;
                        shadow_rect.loc.y += 4.0;
                        elements.push(overlay.fill(
                            &ss.badge_shadow_id,
                            geometry.shape(shadow_rect, 14),
                            panel_shadow,
                        ));
                    }
                }

                // Anchor accent corner brackets outside the selection interior so captured pixels
                // and visible content remain unobstructed right up to the border.
                let t = 2.5;
                let arm = (sel_f.size.w.min(sel_f.size.h) * 0.4).clamp(6.0, 14.0);
                let x0 = sel_f.loc.x;
                let y0 = sel_f.loc.y;
                let x1 = sel_f.loc.x + sel_f.size.w;
                let y1 = sel_f.loc.y + sel_f.size.h;
                let brackets = [
                    Rectangle::new((x0 - t, y0 - t).into(), (arm + t, t).into()),
                    Rectangle::new((x0 - t, y0 - t).into(), (t, arm + t).into()),
                    Rectangle::new((x1 - arm, y0 - t).into(), (arm + t, t).into()),
                    Rectangle::new((x1, y0 - t).into(), (t, arm + t).into()),
                    Rectangle::new((x0 - t, y1).into(), (arm + t, t).into()),
                    Rectangle::new((x0 - t, y1 - arm).into(), (t, arm + t).into()),
                    Rectangle::new((x1 - arm, y1).into(), (arm + t, t).into()),
                    Rectangle::new((x1, y1 - arm).into(), (t, arm + t).into()),
                ];
                let bracket_color = overlay::color(accent, 0.98);
                for (id, rect) in ss.bracket_ids.iter().zip(brackets) {
                    if let Some(visible) = intersect_rect_f64(rect, output_rect) {
                        elements.push(overlay.fill(id, geometry.shape(visible, 1), bracket_color));
                    }
                }

                // Ring::overlay strokes outward from its shape rect, so both hairlines stay strictly
                // outside the selected cutout.
                elements.push(overlay.stroke(
                    &ss.border_inner_id,
                    geometry.shape(sel_f, 0),
                    1.0,
                    overlay::color([1.0, 1.0, 1.0, 1.0], 0.96),
                ));
                elements.push(overlay.stroke(
                    &ss.border_outer_id,
                    geometry.shape(expand_rect_f64(sel_f, 1.0), 0),
                    1.0,
                    overlay::color([0.02, 0.03, 0.06, 1.0], 0.72),
                ));

                for (slot, band) in scrim_cutout_bands(output_rect, vis).into_iter().enumerate() {
                    if let Some(band) = band {
                        elements.push(overlay.fill(
                            &ss.scrim_ids[slot],
                            geometry.shape(band, 0),
                            scrim_color,
                        ));
                    }
                }
            } else {
                elements.push(overlay.fill(
                    &ss.scrim_ids[0],
                    geometry.shape(output_rect, 0),
                    scrim_color,
                ));
            }
        } else {
            let show_hud = self.state.active_output_identity().as_ref() == output
                && output_rect.size.w >= 260.0
                && output_rect.size.h >= 80.0;
            if show_hud {
                let mut key_caches = ss.hud_key_labels.borrow_mut();
                let mut desc_caches = ss.hud_desc_labels.borrow_mut();
                let [k0, k1, k2] = &mut *key_caches;
                let [d0, d1, d2] = &mut *desc_caches;
                let rendered = [
                    (k0, d0, HUD_SEGMENTS[0]),
                    (k1, d1, HUD_SEGMENTS[1]),
                    (k2, d2, HUD_SEGMENTS[2]),
                ]
                .into_iter()
                .map(|(kc, dc, (key, desc))| {
                    let key_label =
                        kc.render(key, 80, 20, 12.0, geometry.scale, [244, 246, 252, 255])?;
                    let desc_label =
                        dc.render(desc, 140, 22, 12.5, geometry.scale, [200, 207, 222, 255])?;
                    Some((key_label, desc_label))
                })
                .collect::<Option<Vec<_>>>();

                if let Some(rendered) = rendered {
                    let pad_x = 14.0;
                    let key_pad_x = 7.0;
                    let key_h = 22.0;
                    let key_desc_gap = 7.0;
                    let group_gap = 12.0;
                    let sep_w = 1.0;
                    let sep_h = 14.0;
                    let pill_h = 38.0;

                    let content_w: f64 = rendered
                        .iter()
                        .map(|(key_label, desc_label)| {
                            let kw = f64::from(key_label.logical_size().w) + key_pad_x * 2.0;
                            let dw = f64::from(desc_label.logical_size().w);
                            kw + key_desc_gap + dw
                        })
                        .sum::<f64>()
                        + (group_gap * 2.0 + sep_w) * 2.0;
                    let pill_w = pad_x * 2.0 + content_w;

                    if pill_w <= output_rect.size.w - 24.0 {
                        let pill_x = output_rect.loc.x + (output_rect.size.w - pill_w) * 0.5;
                        let pill_y = output_rect.loc.y + output_rect.size.h - pill_h - 34.0;
                        let pill_rect =
                            Rectangle::new((pill_x, pill_y).into(), (pill_w, pill_h).into());

                        let mut cursor_x = pill_x + pad_x;
                        let mut keycap_rects = Vec::with_capacity(3);
                        let mut sep_rects = Vec::with_capacity(2);
                        let mut backdrop_deferred = Vec::with_capacity(8);

                        for (index, (key_label, desc_label)) in rendered.into_iter().enumerate() {
                            let ks = key_label.logical_size();
                            let ds = desc_label.logical_size();
                            let keycap_w = f64::from(ks.w) + key_pad_x * 2.0;
                            let keycap_rect = Rectangle::new(
                                (cursor_x, pill_y + (pill_h - key_h) * 0.5).into(),
                                (keycap_w, key_h).into(),
                            );
                            let key_label_rect = Rectangle::new(
                                (
                                    cursor_x + key_pad_x,
                                    pill_y + (pill_h - f64::from(ks.h)) * 0.5,
                                )
                                    .into(),
                                ks.to_f64(),
                            );
                            let desc_x = cursor_x + keycap_w + key_desc_gap;
                            let desc_label_rect = Rectangle::new(
                                (desc_x, pill_y + (pill_h - f64::from(ds.h)) * 0.5).into(),
                                ds.to_f64(),
                            );

                            elements.push(key_label.element(
                                renderer,
                                geometry.shape(key_label_rect, 0).rect.loc,
                                1.0,
                            )?);
                            elements.push(desc_label.element(
                                renderer,
                                geometry.shape(desc_label_rect, 0).rect.loc,
                                1.0,
                            )?);
                            keycap_rects.push(keycap_rect);

                            cursor_x = desc_x + f64::from(ds.w);
                            if index + 1 < HUD_SEGMENTS.len() {
                                cursor_x += group_gap;
                                sep_rects.push(Rectangle::new(
                                    (cursor_x, pill_y + (pill_h - sep_h) * 0.5).into(),
                                    (sep_w, sep_h).into(),
                                ));
                                cursor_x += sep_w + group_gap;
                            }
                        }

                        let key_border = overlay::color([1.0, 1.0, 1.0, 1.0], 0.14);
                        let key_fill = overlay::color(overlay::CARD, 0.92);
                        for (index, rect) in keycap_rects.into_iter().enumerate() {
                            let shape = geometry.shape(rect, 6);
                            backdrop_deferred.push(overlay.stroke(
                                &ss.hud_key_border_ids[index],
                                shape,
                                1.0,
                                key_border,
                            ));
                            backdrop_deferred.push(overlay.fill(
                                &ss.hud_key_bg_ids[index],
                                shape,
                                key_fill,
                            ));
                        }
                        for (index, rect) in sep_rects.into_iter().enumerate() {
                            backdrop_deferred.push(overlay.fill(
                                &ss.hud_sep_ids[index],
                                geometry.shape(rect, 0),
                                key_border,
                            ));
                        }
                        elements.extend(backdrop_deferred);

                        let pill_shape = geometry.shape(pill_rect, 19);
                        elements.push(overlay.stroke(
                            &ss.badge_border_id,
                            pill_shape,
                            1.0,
                            overlay::color(overlay::OUTLINE, 1.0),
                        ));
                        elements.push(overlay.fill(&ss.badge_bg_id, pill_shape, panel_fill));
                        if let Some(blurred) = overlay.blur(&ss.badge_blur, pill_shape, 1.0) {
                            elements.push(blurred);
                        }
                        let mut shadow_rect = pill_rect;
                        shadow_rect.loc.y += 6.0;
                        elements.push(overlay.fill(
                            &ss.badge_shadow_id,
                            geometry.shape(shadow_rect, 19),
                            panel_shadow,
                        ));
                    }
                }
            }

            if output_rect.contains(active.cursor) {
                let cx = active.cursor.x.floor().clamp(
                    output_rect.loc.x,
                    (output_rect.loc.x + output_rect.size.w - 1.0).max(output_rect.loc.x),
                );
                let cy = active.cursor.y.floor().clamp(
                    output_rect.loc.y,
                    (output_rect.loc.y + output_rect.size.h - 1.0).max(output_rect.loc.y),
                );
                let gap = 10.0;
                let guide_color = overlay::color([0.94, 0.96, 1.0, 1.0], 0.36);
                let ox0 = output_rect.loc.x;
                let oy0 = output_rect.loc.y;
                let ox1 = output_rect.loc.x + output_rect.size.w;
                let oy1 = output_rect.loc.y + output_rect.size.h;
                let band = |x0: f64, y0: f64, x1: f64, y1: f64| {
                    (x1 - x0 > 0.0 && y1 - y0 > 0.0)
                        .then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
                };
                let guides = [
                    band(ox0, cy, (cx - gap).min(ox1), cy + 1.0),
                    band((cx + gap + 1.0).max(ox0), cy, ox1, cy + 1.0),
                    band(cx, oy0, cx + 1.0, (cy - gap).min(oy1)),
                    band(cx, (cy + gap + 1.0).max(oy0), cx + 1.0, oy1),
                ];
                for (id, guide) in ss.crosshair_ids.iter().zip(guides) {
                    if let Some(rect) = guide {
                        elements.push(overlay.fill(id, geometry.shape(rect, 0), guide_color));
                    }
                }
            }

            elements.push(overlay.fill(
                &ss.scrim_ids[0],
                geometry.shape(output_rect, 0),
                scrim_color,
            ));
        }

        Ok(elements)
    }

    fn screenshot_badge_output(&self, sel: &Rectangle<f64, Logical>) -> Option<WeakOutput> {
        self.state
            .outputs
            .iter()
            .find(|entry| entry.configuration.bounds().contains(sel.loc))
            .or_else(|| {
                self.state
                    .outputs
                    .iter()
                    .find(|entry| rect_overlaps(*sel, entry.configuration.bounds()))
            })
            .map(|entry| entry.output.downgrade())
    }
}

fn rect_overlaps(a: Rectangle<f64, Logical>, b: Rectangle<f64, Logical>) -> bool {
    let ax1 = a.loc.x + a.size.w;
    let ay1 = a.loc.y + a.size.h;
    let bx1 = b.loc.x + b.size.w;
    let by1 = b.loc.y + b.size.h;
    a.loc.x < bx1 && ax1 > b.loc.x && a.loc.y < by1 && ay1 > b.loc.y
}

fn rect_contained_in(inner: Rectangle<f64, Logical>, outer: Rectangle<f64, Logical>) -> bool {
    const EPS: f64 = 1e-6;
    inner.loc.x >= outer.loc.x - EPS
        && inner.loc.y >= outer.loc.y - EPS
        && inner.loc.x + inner.size.w <= outer.loc.x + outer.size.w + EPS
        && inner.loc.y + inner.size.h <= outer.loc.y + outer.size.h + EPS
}

fn expand_rect_f64(rect: Rectangle<f64, Logical>, margin: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        (rect.loc.x - margin, rect.loc.y - margin).into(),
        (rect.size.w + margin * 2.0, rect.size.h + margin * 2.0).into(),
    )
}

fn intersect_rect_f64(
    a: Rectangle<f64, Logical>,
    b: Rectangle<f64, Logical>,
) -> Option<Rectangle<f64, Logical>> {
    let x0 = a.loc.x.max(b.loc.x);
    let y0 = a.loc.y.max(b.loc.y);
    let x1 = (a.loc.x + a.size.w).min(b.loc.x + b.size.w);
    let y1 = (a.loc.y + a.size.h).min(b.loc.y + b.size.h);
    (x1 > x0 && y1 > y0).then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
}

fn scrim_cutout_bands(
    outer: Rectangle<f64, Logical>,
    hole: Rectangle<f64, Logical>,
) -> [Option<Rectangle<f64, Logical>>; 4] {
    let ox0 = outer.loc.x;
    let oy0 = outer.loc.y;
    let ox1 = outer.loc.x + outer.size.w;
    let oy1 = outer.loc.y + outer.size.h;

    let hx0 = hole.loc.x;
    let hy0 = hole.loc.y;
    let hx1 = hole.loc.x + hole.size.w;
    let hy1 = hole.loc.y + hole.size.h;

    let band = |x0: f64, y0: f64, x1: f64, y1: f64| {
        (x1 - x0 > 0.0 && y1 - y0 > 0.0)
            .then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
    };

    [
        band(ox0, oy0, ox1, hy0),
        band(ox0, hy1, ox1, oy1),
        band(ox0, hy0, hx0, hy1),
        band(hx1, hy0, ox1, hy1),
    ]
}

fn render_scene_argb<R, T>(
    renderer: &mut R,
    size: Size<i32, Physical>,
    scale: f64,
    clear_color: Color32F,
    elements: &[SceneElement<R>],
) -> io::Result<Vec<u8>>
where
    R: AppearanceRenderer + Offscreen<T> + ExportMem + Bind<T>,
    R::TextureId: Send + Clone + 'static,
    R::Error: std::error::Error + Send + Sync + 'static,
    smithay::backend::renderer::damage::Error<R::Error>: std::error::Error + Send + Sync + 'static,
{
    let buffer_coord_size: Size<i32, BufferCoord> = (size.w, size.h).into();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, buffer_coord_size)
        .map_err(io::Error::other)?;
    let mut compositor = OutputCompositor::new(OutputGeometry {
        size,
        scale: scale.into(),
        transform: Transform::Normal,
    });
    let mut target = renderer.bind(&mut image).map_err(io::Error::other)?;
    let rendered = compositor
        .render(renderer, &mut target, 0, elements, clear_color)
        .map_err(io::Error::other)?;
    rendered.sync.wait().map_err(io::Error::other)?;
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size(buffer_coord_size),
            Fourcc::Argb8888,
        )
        .map_err(io::Error::other)?;
    let raw = renderer.map_texture(&mapping).map_err(io::Error::other)?;
    Ok(raw.to_vec())
}

fn encode_argb_png(raw: &[u8], width: u32, height: u32) -> io::Result<CapturedScreenshot> {
    let mut rgba = Vec::with_capacity(raw.len());
    for &pixel in raw.as_chunks::<4>().0 {
        let value = u32::from_ne_bytes(pixel);
        rgba.extend_from_slice(&[
            (value >> 16) as u8,
            (value >> 8) as u8,
            value as u8,
            (value >> 24) as u8,
        ]);
    }
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(&rgba).map_err(io::Error::other)?;
    }
    Ok(CapturedScreenshot {
        png: encoded,
        width,
        height,
    })
}
