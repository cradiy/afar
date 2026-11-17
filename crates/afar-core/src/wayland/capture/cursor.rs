use smithay::{
    backend::renderer::{
        element::{Element, Id},
        utils::CommitCounter,
    },
    input::pointer::PointerHandle,
    output::Output,
    reexports::wayland_server::protocol::wl_pointer::WlPointer,
    utils::{Buffer, Physical, Point, Rectangle, Size, Transform},
    wayland::{
        image_copy_capture::{CursorSession, CursorSessionRef},
        shm::BufferCopyError,
    },
};

use super::super::{CursorImage, SceneElement, appearance::AppearanceRenderer};
use super::*;

#[derive(Default)]
pub(super) struct Cursors {
    visual: Option<Visual>,
    generation: u64,
    entries: Vec<Entry>,
    pending: Vec<Pending>,
}

struct Entry {
    session: CursorSession,
    size: Option<Size<i32, Physical>>,
    completed: Option<u64>,
}
struct Pending {
    session: CursorSessionRef,
    frame: Frame,
    size: Size<i32, Physical>,
}
struct Visual {
    bounds: Rectangle<i32, Physical>,
    hotspot: Point<i32, Physical>,
    elements: Vec<ImageElement>,
}
#[derive(PartialEq)]
struct ImageElement {
    id: Id,
    commit: CommitCounter,
    rect: Rectangle<i32, Physical>,
    src: Rectangle<f64, Buffer>,
    transform: Transform,
    alpha: f32,
}

pub(crate) struct Request {
    pub(super) frame: Frame,
    pub(super) configuration: OutputConfiguration,
    session: CursorSessionRef,
    output: Output,
    epoch: u64,
    generation: u64,
    hotspot: Point<i32, Physical>,
}

fn valid_pointer(state: &State, pointer: &WlPointer) -> bool {
    pointer.is_alive()
        && PointerHandle::<State>::from_resource(pointer).as_ref() == Some(&state.pointer)
}
fn position(
    state: &State,
    source: &ImageCaptureSource,
    visual: &Visual,
) -> Option<Point<i32, Buffer>> {
    if visual.elements.is_empty()
        || !state.pointer_present
        || matches!(state.cursor_image(), CursorImage::Hidden)
    {
        return None;
    }
    let configuration = state.source_configuration(source)?;
    let global = state.pointer.current_location();
    let local = if let Some(mapping) = source.user_data().get::<WindowMapping>() {
        let window = state.windows.get(&mapping.id.surface)?;
        if window.is_minimized() {
            return None;
        }
        state.surface_transform(window.surface())?.local(global) - configuration.location.to_f64()
    } else {
        global - configuration.location.to_f64()
    };
    let physical = local.to_physical(configuration.scale);
    if physical.x.round() < f64::from(i32::MIN)
        || physical.x.round() > f64::from(i32::MAX)
        || physical.y.round() < f64::from(i32::MIN)
        || physical.y.round() > f64::from(i32::MAX)
    {
        return None;
    }
    let position: Point<i32, Physical> = physical.to_i32_round();
    let left = i64::from(position.x) - i64::from(visual.hotspot.x);
    let top = i64::from(position.y) - i64::from(visual.hotspot.y);
    if left >= i64::from(configuration.size.w)
        || top >= i64::from(configuration.size.h)
        || left + i64::from(visual.bounds.size.w) <= 0
        || top + i64::from(visual.bounds.size.h) <= 0
    {
        return None;
    }
    Some((position.x, position.y).into())
}

impl Cursors {
    pub(super) fn active(&self) -> bool {
        !self.entries.is_empty()
    }
    pub(super) fn invalidate_constraints(&mut self) {
        for entry in &mut self.entries {
            entry.size = None;
        }
    }
    pub(super) fn abort(&mut self, frame: &FrameRef) {
        self.pending.retain(|request| request.frame != *frame);
    }
    pub(super) fn ready(&self, state: &State) -> bool {
        self.visual.as_ref().is_some_and(|visual| {
            self.pending.iter().any(|pending| {
                self.entries.iter().any(|entry| {
                    entry.session == pending.session && entry.completed != Some(self.generation)
                }) && position(state, &pending.session.source(), visual).is_some()
            })
        })
    }
    fn refresh(&mut self, state: &State) {
        let capture = state.capture.as_ref().unwrap();
        self.entries.retain(|entry| {
            capture
                .copy
                .cursor_sessions()
                .iter()
                .any(|session| &entry.session == session)
        });
        for entry in self.entries.extract_if(.., |entry| {
            !valid_pointer(state, &entry.session.pointer())
                || state
                    .source_configuration(&entry.session.source())
                    .is_none()
        }) {
            entry.session.set_cursor_pos(None);
            entry.session.stop();
        }
        if self.entries.is_empty() || state.capture_configuration().is_none() {
            self.visual = None;
        }
        for request in self.pending.extract_if(.., |request| {
            request.frame.has_failed()
                || !self
                    .entries
                    .iter()
                    .any(|entry| entry.session == request.session)
        }) {
            request.frame.fail(CaptureFailureReason::Stopped);
        }
        let Some(visual) = &self.visual else {
            return;
        };
        for entry in &mut self.entries {
            if entry.size != Some(visual.bounds.size) {
                entry.session.update_constraints(cursor_constraints(
                    visual.bounds.size,
                    state.capture_dmabuf.as_ref(),
                ));
                entry.size = Some(visual.bounds.size);
            }
            entry
                .session
                .set_cursor_pos(position(state, &entry.session.source(), visual));
        }
    }
    pub(super) fn take_ready(&mut self, state: &State) -> Vec<Request> {
        let Some(visual) = &self.visual else {
            return Vec::new();
        };
        let mut ready = Vec::new();
        for pending in self.pending.extract_if(.., |pending| {
            pending.size != visual.bounds.size
                || (self.entries.iter().any(|entry| {
                    entry.session == pending.session && entry.completed != Some(self.generation)
                }) && position(state, &pending.session.source(), visual).is_some())
        }) {
            if pending.size != visual.bounds.size {
                pending.frame.fail(CaptureFailureReason::BufferConstraints);
                continue;
            }
            let mut configuration = state.capture_configuration().unwrap();
            configuration.size = visual.bounds.size;
            configuration.location = (0, 0).into();
            let capture = state.capture.as_ref().unwrap();
            ready.push(Request {
                configuration,
                frame: pending.frame,
                session: pending.session,
                output: state.outputs.focused().unwrap().output.clone(),
                epoch: capture.epoch,
                generation: self.generation,
                hotspot: visual.hotspot,
            });
        }
        ready
    }
}

fn cursor_constraints(
    size: Size<i32, Physical>,
    dma: Option<&CaptureDmabufCapabilities>,
) -> BufferConstraints {
    constraints(
        OutputConfiguration {
            size,
            location: (0, 0).into(),
            scale: 1.,
            refresh_millihertz: 0,
        },
        dma,
    )
}

impl State {
    pub(super) fn refresh_cursor_captures(&mut self) {
        let Some(capture) = &mut self.capture else {
            return;
        };
        let mut cursors = std::mem::take(&mut capture.cursors);
        cursors.refresh(self);
        self.capture.as_mut().unwrap().cursors = cursors;
    }
    pub(super) fn new_cursor_capture(&mut self, session: CursorSession) {
        if !valid_pointer(self, &session.pointer())
            || self.source_configuration(&session.source()).is_none()
        {
            session.stop();
            return;
        }
        self.capture.as_mut().unwrap().cursors.entries.push(Entry {
            session,
            size: None,
            completed: None,
        });
        self.refresh_cursor_captures();
        self.output_update = true;
    }
    pub(super) fn request_cursor_capture(&mut self, session: &CursorSessionRef, frame: Frame) {
        self.refresh_output_captures();
        if frame.has_failed() {
            return;
        }
        let capture = self.capture.as_mut().unwrap();
        let Some(entry) = capture
            .cursors
            .entries
            .iter()
            .find(|entry| &entry.session == session)
        else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };
        if smithay::wayland::dmabuf::get_dmabuf(&frame.buffer())
            .is_ok_and(|dma| !dma.flags().is_empty())
        {
            frame.fail(CaptureFailureReason::BufferConstraints);
            return;
        }
        let size = entry
            .size
            .expect("cursor frames are requested after constraints");
        capture.cursors.pending.push(Pending {
            session: session.clone(),
            frame,
            size,
        });
        self.output_update |= self.capture.as_ref().unwrap().cursors.ready(self);
    }
}

impl WaylandServer {
    /// Whether capture needs compositor-rendered theme cursors, including in a nested session.
    pub fn capture_cursor_active(&self) -> bool {
        self.screencopy_active()
            || self
                .state
                .export_dmabuf
                .as_ref()
                .is_some_and(|export| export.paint_cursor())
            || self.state.capture.as_ref().is_some_and(|capture| {
                capture.cursors.active()
                    || capture
                        .sessions
                        .iter()
                        .any(|entry| entry.session.draw_cursor())
            })
    }
    pub(crate) fn capture_cursor_bounds(&self) -> Option<Rectangle<i32, Physical>> {
        self.state
            .capture
            .as_ref()?
            .cursors
            .visual
            .as_ref()
            .map(|visual| visual.bounds)
    }
    pub(crate) fn has_cursor_captures(&self) -> bool {
        self.state
            .capture
            .as_ref()
            .is_some_and(|capture| capture.cursors.active())
    }
    pub(crate) fn cursor_capture_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R::TextureId: Clone + 'static,
    {
        let Some(configuration) = self.output_configuration() else {
            return Ok(Vec::new());
        };
        if let (CursorImage::Surface { surface, .. }, Some(_)) =
            (self.cursor_image(), self.cursor_position())
        {
            self.surface_tree_render_elements(
                surface,
                renderer,
                (0., 0.).into(),
                configuration.scale.into(),
            )
            .map(|elements| elements.into_iter().map(SceneElement::Surface).collect())
        } else {
            Ok(Vec::new())
        }
    }
    /// Snapshot the imported cursor, independently of desktop pixels and pointer motion.
    pub(crate) fn update_capture_cursor<'a, E: Element + 'a>(
        &mut self,
        elements: impl Iterator<Item = &'a E> + Clone,
        image_hotspot: Point<i32, Physical>,
    ) {
        let Some(configuration) = self.state.capture_configuration() else {
            return;
        };
        if !self.has_cursor_captures() {
            return;
        }
        let scale = configuration.scale.into();
        let elements = elements.filter(|element| !element.geometry(scale).is_empty());
        let extents = elements
            .clone()
            .fold(None::<(i64, i64, i64, i64)>, |bounds, element| {
                let rect = element.geometry(scale);
                let left = i64::from(rect.loc.x);
                let top = i64::from(rect.loc.y);
                let right = left + i64::from(rect.size.w);
                let bottom = top + i64::from(rect.size.h);
                Some(
                    bounds.map_or((left, top, right, bottom), |(x1, y1, x2, y2)| {
                        (x1.min(left), y1.min(top), x2.max(right), y2.max(bottom))
                    }),
                )
            });
        let geometry = || -> Option<(Rectangle<i32, Physical>, Point<i32, Physical>)> {
            // Hidden cursors have a transparent one-pixel image and pause capture.
            let Some((left, top, right, bottom)) = extents else {
                return Some((Rectangle::from_size((1, 1).into()), (0, 0).into()));
            };
            let bounds = Rectangle::new(
                (i32::try_from(left).ok()?, i32::try_from(top).ok()?).into(),
                (
                    i32::try_from(right - left).ok()?,
                    i32::try_from(bottom - top).ok()?,
                )
                    .into(),
            );
            bounds.size.w.checked_mul(bounds.size.h)?.checked_mul(4)?;
            bounds.loc.x.checked_neg()?;
            bounds.loc.y.checked_neg()?;
            let hotspot = (
                i32::try_from(i64::from(image_hotspot.x) - left).ok()?,
                i32::try_from(i64::from(image_hotspot.y) - top).ok()?,
            )
                .into();
            Some((bounds, hotspot))
        };
        let Some((bounds, hotspot)) = geometry() else {
            log::warn!("Cursor capture cannot represent image extent {extents:?}");
            let cursors = &mut self.state.capture.as_mut().unwrap().cursors;
            for entry in cursors.entries.drain(..) {
                entry.session.set_cursor_pos(None);
                entry.session.stop();
            }
            for pending in cursors.pending.drain(..) {
                pending.frame.fail(CaptureFailureReason::Stopped);
            }
            cursors.visual = None;
            return;
        };
        let key = || {
            elements.clone().map(|element| ImageElement {
                id: element.id().clone(),
                commit: element.current_commit(),
                rect: Rectangle::new(
                    element.geometry(scale).loc - bounds.loc,
                    element.geometry(scale).size,
                ),
                src: element.src(),
                transform: element.transform(),
                alpha: element.alpha(),
            })
        };
        let cursors = &mut self.state.capture.as_mut().unwrap().cursors;
        if cursors.visual.as_ref().is_none_or(|previous| {
            previous.bounds.size != bounds.size
                || previous.hotspot != hotspot
                || previous.elements.len() != elements.clone().count()
                || !previous
                    .elements
                    .iter()
                    .zip(key())
                    .all(|(previous, current)| *previous == current)
        }) {
            cursors.generation = cursors
                .generation
                .checked_add(1)
                .expect("cursor image generation exhausted");
            cursors.visual = Some(Visual {
                bounds,
                hotspot,
                elements: key().collect(),
            });
        } else {
            cursors.visual.as_mut().unwrap().bounds = bounds;
        }
        self.state.refresh_cursor_captures();
    }
    pub(super) fn complete_cursor_capture(
        &mut self,
        request: Request,
        pixels: Option<&[u8]>,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        if request.frame.has_failed() {
            return Ok(());
        }
        let valid = self
            .state
            .capture
            .as_ref()
            .is_some_and(|capture| capture.active && capture.epoch == request.epoch)
            && self
                .state
                .outputs
                .focused()
                .is_some_and(|output| output.output == request.output)
            && valid_pointer(&self.state, &request.session.pointer())
            && self
                .state
                .source_configuration(&request.session.source())
                .is_some();
        if !valid {
            request.frame.fail(CaptureFailureReason::Stopped);
            return Ok(());
        }
        let cursors = &self.state.capture.as_ref().unwrap().cursors;
        if cursors
            .visual
            .as_ref()
            .is_none_or(|visual| visual.bounds.size != request.configuration.size)
            || self.state.outputs.focused().unwrap().configuration.scale
                != request.configuration.scale
        {
            request.frame.fail(CaptureFailureReason::BufferConstraints);
            return Ok(());
        }
        if let Some(pixels) = pixels {
            let size = request.configuration.size;
            let layout = BufferData {
                offset: 0,
                width: size.w,
                height: size.h,
                stride: size.w * 4,
                format: wl_shm::Format::Argb8888,
            };
            if let Err(error) = copy_buffer_contents(&request.frame.buffer(), pixels, layout) {
                request
                    .frame
                    .fail(if matches!(error, BufferCopyError::InvalidLayout) {
                        CaptureFailureReason::BufferConstraints
                    } else {
                        CaptureFailureReason::Unknown
                    });
                return Err(error);
            }
        }
        let capture = self.state.capture.as_mut().unwrap();
        if let Some(entry) = capture
            .cursors
            .entries
            .iter_mut()
            .find(|entry| entry.session == request.session)
        {
            entry.completed = Some(request.generation);
        }
        // Hotspots take effect with ready, so use the captured image's snapshot.
        request
            .session
            .set_cursor_hotspot((request.hotspot.x, request.hotspot.y));
        request.frame.success(
            Transform::Normal,
            Some(vec![Rectangle::from_size(
                (request.configuration.size.w, request.configuration.size.h).into(),
            )]),
            stamp,
        );
        Ok(())
    }
}
