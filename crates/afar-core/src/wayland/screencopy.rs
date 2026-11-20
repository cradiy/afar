use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc, Modifier},
        renderer::{
            Color32F,
            damage::OutputDamageTracker,
            element::{Element, Kind},
        },
    },
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self as frame, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self as manager, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::ClientId,
            protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_shm},
        },
    },
    utils::{Physical, Rectangle, Transform},
    wayland::shm::{BufferCopyError, BufferData, copy_buffer_contents, with_buffer_contents},
};

use super::{ClientState, OutputConfiguration, State, WaylandServer};

// Bound compositor-owned pending work independently for each native connection.
const MAX_FRAMES_PER_CLIENT: usize = 64;
const MAX_DAMAGE_HISTORY: usize = 32;
const MAX_DAMAGE_RECTS: usize = 16;

type Rect = Rectangle<i32, Physical>;
type CaptureScope = (WeakOutput, bool);
type LastCopy = Arc<Mutex<HashMap<CaptureScope, CapturedFrame>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CapturedFrame {
    region: Rect,
    revision: u64,
}

struct RequestedRegion {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Clone)]
struct Specification {
    output: Output,
    configuration: OutputConfiguration,
    generation: u64,
    region: Rect,
    cursor: bool,
    dmabuf: bool,
}

enum Phase {
    Awaiting,
    Queued { buffer: WlBuffer, damage: bool },
    InFlight,
    Done,
}

pub(super) struct FrameData {
    specification: Option<Specification>,
    manager: LastCopy,
    phase: Mutex<Phase>,
    used: Mutex<bool>,
}

pub(super) struct Screencopy {
    managers: Vec<Weak<ZwlrScreencopyManagerV1>>,
    frames: Vec<Weak<ZwlrScreencopyFrameV1>>,
    supported: bool,
    revision: u64,
    damage: HashMap<CaptureScope, Damage>,
}

struct Damage {
    configuration: OutputConfiguration,
    generation: u64,
    clear: Color32F,
    tracker: OutputDamageTracker,
    revision: u64,
    floor: u64,
    history: VecDeque<(u64, Vec<Rect>)>,
}

impl Damage {
    fn since(&self, last: u64) -> impl Iterator<Item = Rect> + '_ {
        self.history
            .iter()
            .rev()
            .take_while(move |(revision, _)| *revision > last)
            .flat_map(|(_, damage)| damage.iter().copied())
    }
}

// Collapse highly fragmented damage to its enclosing box, both in retained
// history and when combining many commits into one frame's events.
fn accumulate(damage: impl IntoIterator<Item = Rect>, rectangles: &mut Vec<Rect>) {
    rectangles.clear();
    let mut damage = damage.into_iter();
    rectangles.extend(damage.by_ref().take(MAX_DAMAGE_RECTS));
    if let Some(extra) = damage.next() {
        let bounds = rectangles.drain(..).fold(extra, Rect::merge);
        rectangles.push(damage.fold(bounds, Rect::merge));
    }
}

impl Screencopy {
    pub fn paint_cursor(&self, identity: &WeakOutput) -> bool {
        self.supported && self.tracks(&(identity.clone(), true))
    }

    fn tracks(&self, scope: &CaptureScope) -> bool {
        let (identity, cursor) = scope;
        self.frames
            .iter()
            .filter_map(|frame| frame.upgrade().ok())
            .any(|frame| {
                let data = frame.data::<FrameData>().unwrap();
                data.specification
                    .as_ref()
                    .is_some_and(|spec| spec.output == *identity && spec.cursor == *cursor)
                    && !matches!(*data.phase.lock().unwrap(), Phase::Done)
            })
            || self
                .managers
                .iter()
                .filter_map(|manager| manager.upgrade().ok())
                .any(|manager| {
                    manager
                        .data::<LastCopy>()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .contains_key(scope)
                })
    }
    fn last_copy(data: &FrameData) -> Option<CapturedFrame> {
        let spec = data.specification.as_ref().unwrap();
        data.manager
            .lock()
            .unwrap()
            .get(&(spec.output.downgrade(), spec.cursor))
            .copied()
    }

    fn damaged_regions(
        &self,
        spec: &Specification,
        last: Option<CapturedFrame>,
    ) -> impl Iterator<Item = Rect> + '_ {
        let history = self.damage.get(&(spec.output.downgrade(), spec.cursor));
        let region = spec.region;
        let incremental = last.filter(|last| {
            last.region == region && history.is_none_or(|history| last.revision >= history.floor)
        });
        incremental.is_none().then_some(region).into_iter().chain(
            history
                .zip(incremental)
                .into_iter()
                .flat_map(|(history, last)| history.since(last.revision))
                .filter_map(move |changed| changed.intersection(region)),
        )
    }

    pub fn ready(&self, identity: &WeakOutput) -> bool {
        self.frames
            .iter()
            .filter_map(|frame| frame.upgrade().ok())
            .any(|frame| {
                let data = frame.data::<FrameData>().unwrap();
                let spec = data.specification.as_ref().unwrap();
                spec.output == *identity
                    && match *data.phase.lock().unwrap() {
                        Phase::Queued { damage, .. } => {
                            !damage
                                || self
                                    .damaged_regions(spec, Self::last_copy(data))
                                    .next()
                                    .is_some()
                        }
                        _ => false,
                    }
            })
    }

    pub fn take_requests(&mut self, identity: &WeakOutput) -> Vec<Request> {
        let mut requests = Vec::new();
        for frame in self.frames.iter().filter_map(|frame| frame.upgrade().ok()) {
            let data = frame.data::<FrameData>().unwrap();
            let spec = data.specification.as_ref().unwrap();
            if spec.output != *identity {
                continue;
            }
            let mut phase = data.phase.lock().unwrap();
            let Phase::Queued { damage, .. } = &*phase else {
                continue;
            };
            let mut regions = Vec::new();
            let baseline = Self::last_copy(data);
            if *damage {
                accumulate(self.damaged_regions(spec, baseline), &mut regions);
                if regions.is_empty() {
                    continue;
                }
            }
            let Phase::Queued { buffer, .. } = std::mem::replace(&mut *phase, Phase::InFlight)
            else {
                unreachable!()
            };
            let specification = spec.clone();
            let revision = self
                .damage
                .get(&(identity.clone(), spec.cursor))
                .map_or(0, |damage| damage.revision);
            drop(phase);
            requests.push(Request {
                frame,
                buffer,
                specification,
                revision,
                baseline,
                regions,
            });
        }
        requests
    }
}

pub(crate) struct Request {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    specification: Specification,
    revision: u64,
    baseline: Option<CapturedFrame>,
    regions: Vec<Rect>,
}

fn fail(frame: &ZwlrScreencopyFrameV1) {
    let mut phase = frame.data::<FrameData>().unwrap().phase.lock().unwrap();
    if !matches!(*phase, Phase::Done) {
        *phase = Phase::Done;
        frame.failed();
    }
}

impl Request {
    pub fn buffer(&self) -> &WlBuffer {
        &self.buffer
    }
    pub fn region(&self) -> Rect {
        self.specification.region
    }
    pub fn configuration(&self) -> OutputConfiguration {
        self.specification.configuration
    }
    pub fn paint_cursor(&self) -> bool {
        self.specification.cursor
    }
    pub fn failed(&self) -> bool {
        !self.frame.is_alive()
            || !matches!(
                *self
                    .frame
                    .data::<FrameData>()
                    .unwrap()
                    .phase
                    .lock()
                    .unwrap(),
                Phase::InFlight
            )
    }
    pub fn fail(self) {
        fail(&self.frame);
    }

    pub fn complete(
        self,
        pixels: &[u8],
        transform: Transform,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        if self.failed() {
            return Ok(());
        }
        // Both GLES producers render capture images in the output's normal orientation.
        assert_eq!(transform, Transform::Normal);
        let region = self.specification.region;
        let width = self.specification.configuration.size.w;
        let layout = BufferData {
            offset: (region.loc.y * width + region.loc.x) * 4,
            width: region.size.w,
            height: region.size.h,
            stride: width * 4,
            format: wl_shm::Format::Argb8888,
        };
        if let Err(error) = copy_buffer_contents(&self.buffer, pixels, layout) {
            self.fail();
            return Err(error);
        }
        self.success(stamp);
        Ok(())
    }

    pub fn success(self, stamp: Duration) {
        if self.failed() {
            return;
        }
        let region = self.specification.region;
        let data = self.frame.data::<FrameData>().unwrap();
        *data.phase.lock().unwrap() = Phase::Done;
        let mut copies = data.manager.lock().unwrap();
        let previous = copies.insert(
            (
                self.specification.output.downgrade(),
                self.specification.cursor,
            ),
            CapturedFrame {
                region,
                revision: self.revision,
            },
        );
        drop(copies);
        self.frame.flags(frame::Flags::empty());
        if !self.regions.is_empty() {
            let regions = if previous == self.baseline {
                self.regions.as_slice()
            } else {
                // Another copy finished after submission. Its ready event is now
                // the client's baseline, so the prepared delta may be incomplete.
                std::slice::from_ref(&region)
            };
            for damaged in regions {
                self.frame.damage(
                    (damaged.loc.x - region.loc.x) as u32,
                    (damaged.loc.y - region.loc.y) as u32,
                    damaged.size.w as u32,
                    damaged.size.h as u32,
                );
            }
        }
        self.frame.ready(
            (stamp.as_secs() >> 32) as u32,
            stamp.as_secs() as u32,
            stamp.subsec_nanos(),
        );
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if !self.failed() {
            fail(&self.frame);
        }
    }
}

impl WaylandServer {
    /// Install wlr-screencopy v3 with SHM buffers. Requires a fenced ARGB8888 producer.
    pub fn enable_screencopy(&mut self) {
        if !self.accepting_clients {
            return;
        }
        if let Some(copy) = &mut self.state.screencopy {
            copy.supported = true;
        } else {
            self.display
                .handle()
                .create_global::<State, ZwlrScreencopyManagerV1, _>(3, ());
            self.state.screencopy = Some(Screencopy {
                managers: Vec::new(),
                frames: Vec::new(),
                supported: true,
                revision: 0,
                damage: HashMap::new(),
            });
        }
    }

    pub fn disable_screencopy(&mut self) {
        if let Some(copy) = &mut self.state.screencopy {
            copy.supported = false;
        }
        self.state.refresh_screencopy();
    }

    pub fn screencopy_active(&self) -> bool {
        self.state.screencopy.as_ref().is_some_and(|copy| {
            copy.supported && (!copy.managers.is_empty() || !copy.frames.is_empty())
        })
    }

    /// Observe the same scene variants that capture can render.
    pub fn update_capture_damage<E: Element>(
        &mut self,
        identity: &WeakOutput,
        elements: &[E],
        clear: Color32F,
    ) {
        self.state.refresh_screencopy();
        if !self.screencopy_active() {
            return;
        }
        let Some(configuration) = self.state.readback_configuration(identity) else {
            return;
        };
        let copy = self.state.screencopy.as_mut().unwrap();
        let generation = self.state.outputs.get(identity).unwrap().frame_generation;
        let desktop = (identity.clone(), false);
        if !copy.tracks(&desktop) {
            copy.damage.remove(&desktop);
        } else if elements
            .iter()
            .any(|element| element.kind() == Kind::Cursor)
        {
            let visible: Vec<_> = elements
                .iter()
                .filter(|element| element.kind() != Kind::Cursor)
                .collect();
            copy.observe(desktop, configuration, generation, &visible, clear);
        } else {
            copy.observe(desktop, configuration, generation, elements, clear);
        }
        let overlay = (identity.clone(), true);
        if copy.tracks(&overlay) {
            copy.observe(overlay, configuration, generation, elements, clear);
        } else {
            copy.damage.remove(&overlay);
        }
    }
}

impl Screencopy {
    fn observe<E: Element>(
        &mut self,
        scope: CaptureScope,
        configuration: OutputConfiguration,
        generation: u64,
        elements: &[E],
        clear: Color32F,
    ) {
        let damage = self.damage.entry(scope).or_insert_with(|| Damage {
            configuration,
            generation,
            clear,
            tracker: OutputDamageTracker::new(
                configuration.size,
                configuration.scale,
                Transform::Normal,
            ),
            revision: 0,
            floor: self.revision,
            history: VecDeque::new(),
        });
        if damage.configuration != configuration
            || damage.clear != clear
            || damage.generation != generation
        {
            damage.configuration = configuration;
            damage.generation = generation;
            damage.clear = clear;
            damage.floor = self.revision;
            damage.history.clear();
            damage.tracker = OutputDamageTracker::new(
                configuration.size,
                configuration.scale,
                Transform::Normal,
            );
        }
        if let Some(changed) = damage
            .tracker
            .damage_output(1, elements)
            .expect("capture tracker has an explicit mode")
            .0
        {
            self.revision = self
                .revision
                .checked_add(1)
                .expect("screencopy revision exhausted");
            damage.revision = self.revision;
            let mut regions = if damage.history.len() == MAX_DAMAGE_HISTORY {
                let (revision, regions) = damage.history.pop_front().unwrap();
                damage.floor = revision;
                regions
            } else {
                Vec::new()
            };
            accumulate(changed.iter().copied(), &mut regions);
            damage.history.push_back((damage.revision, regions));
        }
    }
}

impl State {
    pub(super) fn refresh_screencopy(&mut self) {
        let allowed = !self.session_lock.active() && self.rendering_active;
        let outputs = &self.outputs;
        let Some(copy) = &mut self.screencopy else {
            return;
        };
        copy.managers.retain(|manager| manager.upgrade().is_ok());
        copy.frames.retain(|frame| {
            let Ok(frame) = frame.upgrade() else {
                return false;
            };
            let data = frame.data::<FrameData>().unwrap();
            let spec = data.specification.as_ref().unwrap();
            let current = outputs.get(&spec.output.downgrade());
            if !copy.supported
                || !allowed
                || current.and_then(|output| output.readback_configuration())
                    != Some(spec.configuration)
                || current.is_none_or(|output| output.frame_generation != spec.generation)
            {
                fail(&frame);
            }
            !matches!(*data.phase.lock().unwrap(), Phase::Done)
        });
        copy.damage.retain(|(identity, _), _| {
            copy.supported
                && allowed
                && !(copy.managers.is_empty() && copy.frames.is_empty())
                && outputs
                    .get(identity)
                    .and_then(|output| output.readback_configuration())
                    .is_some()
        });
    }

    fn screencopy_frame(
        &mut self,
        manager: &ZwlrScreencopyManagerV1,
        output: WlOutput,
        cursor: bool,
        region: Option<RequestedRegion>,
        id: New<ZwlrScreencopyFrameV1>,
        init: &mut DataInit<'_, Self>,
    ) {
        self.refresh_screencopy();
        let client = manager.client().unwrap();
        manager
            .data::<LastCopy>()
            .unwrap()
            .lock()
            .unwrap()
            .retain(|(identity, _), _| self.outputs.get(identity).is_some());
        let specification = (|| {
            let copy = self.screencopy.as_ref().unwrap();
            if !copy.supported
                || copy
                    .frames
                    .iter()
                    .filter_map(|frame| frame.upgrade().ok())
                    .filter(|frame| {
                        frame
                            .client()
                            .as_ref()
                            .is_some_and(|owner| owner.id() == client.id())
                    })
                    .count()
                    >= MAX_FRAMES_PER_CLIENT
            {
                return None;
            }
            let output = Output::from_resource(&output)?;
            let identity = output.downgrade();
            let configuration = self.readback_configuration(&identity)?;
            let generation = self.outputs.get(&identity)?.frame_generation;
            let region = match region {
                Some(region) if region.width > 0 && region.height > 0 => {
                    let scale = configuration.scale;
                    // Widen before adding untrusted coordinates and clip before converting to i32.
                    let axis = |start: i32, length: i32, bound: i32| {
                        let low = (f64::from(start) * scale)
                            .round()
                            .clamp(0., f64::from(bound)) as i32;
                        let high = ((i64::from(start) + i64::from(length)) as f64 * scale)
                            .round()
                            .clamp(0., f64::from(bound)) as i32;
                        (low, high - low)
                    };
                    let (x, w) = axis(region.x, region.width, configuration.size.w);
                    let (y, h) = axis(region.y, region.height, configuration.size.h);
                    if w <= 0 || h <= 0 {
                        return None;
                    }
                    Rectangle::new((x, y).into(), (w, h).into())
                }
                Some(_) => return None,
                None => Rectangle::from_size(configuration.size),
            };
            Some(Specification {
                output,
                configuration,
                generation,
                region,
                cursor,
                dmabuf: self
                    .capture_dmabuf
                    .as_ref()
                    .is_some_and(|capabilities| capabilities.format.modifier == Modifier::Linear)
                    && manager.version() >= 3,
            })
        })();
        let frame = init.init(
            id,
            FrameData {
                specification,
                manager: manager.data::<LastCopy>().unwrap().clone(),
                phase: Mutex::new(Phase::Awaiting),
                used: Mutex::new(false),
            },
        );
        let Some(spec) = frame.data::<FrameData>().unwrap().specification.as_ref() else {
            fail(&frame);
            return;
        };
        frame.buffer(
            wl_shm::Format::Argb8888,
            spec.region.size.w as u32,
            spec.region.size.h as u32,
            spec.region.size.w as u32 * 4,
        );
        if frame.version() >= 3 {
            if spec.dmabuf {
                frame.linux_dmabuf(
                    Fourcc::Argb8888 as u32,
                    spec.region.size.w as u32,
                    spec.region.size.h as u32,
                );
            }
            frame.buffer_done();
        }
        self.screencopy
            .as_mut()
            .unwrap()
            .frames
            .push(frame.downgrade());
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for State {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, LastCopy::default());
        state
            .screencopy
            .as_mut()
            .unwrap()
            .managers
            .push(manager.downgrade());
    }
    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_unrestricted(&client)
    }
}
impl Dispatch<ZwlrScreencopyManagerV1, LastCopy> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ZwlrScreencopyManagerV1,
        request: manager::Request,
        _: &LastCopy,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => state.screencopy_frame(resource, output, overlay_cursor != 0, None, frame, init),
            manager::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => state.screencopy_frame(
                resource,
                output,
                overlay_cursor != 0,
                Some(RequestedRegion {
                    x,
                    y,
                    width,
                    height,
                }),
                frame,
                init,
            ),
            _ => (),
        }
    }
}
impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: frame::Request,
        data: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (buffer, damage) = match request {
            frame::Request::Copy { buffer } => (buffer, false),
            frame::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let mut used = data.used.lock().unwrap();
        if *used {
            resource.post_error(
                frame::Error::AlreadyUsed,
                "screencopy frame has already received a copy request",
            );
            return;
        }
        *used = true;
        drop(used);
        if matches!(*data.phase.lock().unwrap(), Phase::Done) {
            return;
        }
        let spec = data.specification.as_ref().unwrap();
        let valid = if let Ok(dma) = smithay::wayland::dmabuf::get_dmabuf(&buffer) {
            spec.dmabuf
                && dma.format().code == Fourcc::Argb8888
                && dma.format().modifier == Modifier::Linear
                && dma.size().w == spec.region.size.w
                && dma.size().h == spec.region.size.h
                && dma.flags().is_empty()
        } else {
            with_buffer_contents(&buffer, |_, _, layout| {
                layout.format == wl_shm::Format::Argb8888
                    && layout.width == spec.region.size.w
                    && layout.height == spec.region.size.h
                    && layout.stride == spec.region.size.w * 4
            })
            .unwrap_or(false)
        };
        if !valid {
            resource.post_error(
                frame::Error::InvalidBuffer,
                "screencopy requires an advertised format and matching buffer dimensions and layout",
            );
            return;
        }
        *data.phase.lock().unwrap() = Phase::Queued { buffer, damage };
        state.output_update = true;
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &ZwlrScreencopyFrameV1, data: &FrameData) {
        *data.phase.lock().unwrap() = Phase::Done;
    }
}
