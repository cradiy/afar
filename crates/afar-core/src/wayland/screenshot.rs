use std::{cell::RefCell, io};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{ButtonState, InputTime},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen,
            element::Id,
            gles::{GlesRenderer, GlesTexture},
            pixman::PixmanRenderer,
            utils::CommitCounter,
        },
    },
    input::pointer::{
        AxisFrame, ButtonEvent, CursorIcon, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    output::WeakOutput,
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Size, Transform},
};

use crate::composition::{OutputCompositor, OutputGeometry};

use super::{
    CursorImage, InputActivity, SceneElement, State, WaylandServer, WlSurface,
    appearance::AppearanceRenderer,
    overlay::{self, Overlay, OverlayGeometry},
    text::LabelCache,
};

const DESKTOP_CLEAR: Color32F = Color32F::new(0.055, 0.06, 0.07, 1.0);
const MAX_CAPTURE_DIMENSION: f64 = 16384.0;
const HINT_TEXT: &str = "Drag to select  \u{2022}  Enter: Full screen  \u{2022}  Esc: Cancel";

/// Target to capture as a PNG screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenshotTarget {
    Output(WeakOutput),
    Region(Rectangle<i32, Logical>),
}

struct CaptureGeometry {
    output: Option<WeakOutput>,
    origin: Point<i32, Logical>,
    scale: f64,
    size: Size<i32, Physical>,
}

/// Encoded PNG screenshot and its physical pixel dimensions.
#[derive(Debug, Clone)]
pub struct CapturedScreenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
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
    pending: Option<ScreenshotTarget>,
    scrim_ids: [Id; 4],
    border_id: Id,
    badge_bg_id: Id,
    badge_border_id: Id,
    revision: CommitCounter,
    badge_label: RefCell<LabelCache>,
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
            pending: None,
            scrim_ids: std::array::from_fn(|_| Id::new()),
            border_id: Id::new(),
            badge_bg_id: Id::new(),
            badge_border_id: Id::new(),
            revision: CommitCounter::default(),
            badge_label: RefCell::new(LabelCache::default()),
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn clear_active(&mut self) -> bool {
        let was_active = self.active.take().is_some();
        if was_active {
            self.revision.increment();
        }
        was_active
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
        if let Some(active) = &mut data.screenshot.active {
            active.cursor = event.location;
            if let Some((_, current)) = &mut active.drag {
                *current = event.location;
                data.screenshot.revision.increment();
                data.output_update = true;
            }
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
        self.state.dismiss_popup_grab();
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
        self.state.screenshot.pending = Some(ScreenshotTarget::Output(target));
        true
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

    fn capture_screenshot_with_renderer<R, T>(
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

        let capture = match target {
            ScreenshotTarget::Output(identity) => {
                let entry = self.state.outputs.get(identity).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "Target output is no longer active")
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
        };

        capture
            .size
            .w
            .checked_mul(capture.size.h)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Screenshot dimensions overflow")
            })?;

        let paused_selection = self.state.screenshot.active.take();
        let elements_result = self.scene_render_elements_with_cursor(
            renderer,
            capture.output.as_ref(),
            capture.origin,
            capture.scale.into(),
            false,
        );
        self.state.screenshot.active = paused_selection;
        let elements = elements_result.map_err(io::Error::other)?;

        let buffer_coord_size: Size<i32, BufferCoord> =
            (capture.size.w, capture.size.h).into();
        let mut image = renderer
            .create_buffer(Fourcc::Argb8888, buffer_coord_size)
            .map_err(io::Error::other)?;
        let mut compositor = OutputCompositor::new(OutputGeometry {
            size: capture.size,
            scale: capture.scale.into(),
            transform: Transform::Normal,
        });
        let rgba = {
            let mut target = renderer.bind(&mut image).map_err(io::Error::other)?;
            let rendered = compositor
                .render(renderer, &mut target, 0, &elements, DESKTOP_CLEAR)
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
            rgba
        };

        let width = capture.size.w as u32;
        let height = capture.size.h as u32;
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
            blur: None,
            output: geometry.output,
            revision: ss.revision,
        };
        let scrim_color = overlay::color([0.0, 0.0, 0.0, 1.0], 0.42);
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
                        [242, 244, 250, 255],
                    ) {
                        let label_size = label.logical_size();
                        let pad_x = 10.0;
                        let pill_w = f64::from(label_size.w) + pad_x * 2.0;
                        let pill_h = 26.0;
                        let margin = 8.0;
                        let pill_x = sel_f.loc.x.clamp(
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
                        let label_rect = Rectangle::new(
                            (
                                pill_x + pad_x,
                                pill_y + (pill_h - f64::from(label_size.h)) * 0.5,
                            )
                                .into(),
                            label_size.to_f64(),
                        );
                        let label_phys = geometry.shape(label_rect, 0).rect.loc;
                        elements.push(label.element(renderer, label_phys, 1.0)?);
                        let pill_shape = geometry.shape(pill_rect, 8);
                        elements.push(overlay.stroke(
                            &ss.badge_border_id,
                            pill_shape,
                            1.0,
                            overlay::color(overlay::OUTLINE, 1.0),
                        ));
                        elements.push(overlay.fill(
                            &ss.badge_bg_id,
                            pill_shape,
                            overlay::color(overlay::PANEL, 0.94),
                        ));
                    }
                }

                let border_color = overlay::color(overlay::accent_from(self.state.appearance), 0.96);
                elements.push(overlay.stroke(
                    &ss.border_id,
                    geometry.shape(sel_f, 0),
                    2.0,
                    border_color,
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
            let show_hint = self.state.active_output_identity().as_ref() == output;
            if show_hint
                && output_rect.size.w >= 260.0
                && output_rect.size.h >= 80.0
                && let Some(label) = ss.badge_label.borrow_mut().render(
                    HINT_TEXT,
                    (output_rect.size.w - 48.0).min(460.0).floor() as i32,
                    26,
                    13.0,
                    geometry.scale,
                    [240, 242, 250, 255],
                )
            {
                let label_size = label.logical_size();
                let pad_x = 14.0;
                let pill_w = f64::from(label_size.w) + pad_x * 2.0;
                let pill_h = 30.0;
                let pill_x = output_rect.loc.x + (output_rect.size.w - pill_w) * 0.5;
                let pill_y = output_rect.loc.y + 24.0;
                let pill_rect =
                    Rectangle::new((pill_x, pill_y).into(), (pill_w, pill_h).into());
                let label_rect = Rectangle::new(
                    (
                        pill_x + pad_x,
                        pill_y + (pill_h - f64::from(label_size.h)) * 0.5,
                    )
                        .into(),
                    label_size.to_f64(),
                );
                let label_phys = geometry.shape(label_rect, 0).rect.loc;
                elements.push(label.element(renderer, label_phys, 1.0)?);
                let pill_shape = geometry.shape(pill_rect, 10);
                elements.push(overlay.stroke(
                    &ss.badge_border_id,
                    pill_shape,
                    1.0,
                    overlay::color(overlay::OUTLINE, 1.0),
                ));
                elements.push(overlay.fill(
                    &ss.badge_bg_id,
                    pill_shape,
                    overlay::color(overlay::PANEL, 0.94),
                ));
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
