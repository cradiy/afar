use std::{
    cell::RefCell,
    collections::HashMap,
    fs, io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{Axis, AxisSource, ButtonState, InputTime, KeyState},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen, element::Id,
            gles::{GlesRenderer, GlesTexture},
            pixman::PixmanRenderer,
            utils::CommitCounter,
        },
    },
    input::{
        Seat, SeatState,
        keyboard::{FilterResult, KeyboardHandle, Keycode, XkbConfig},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, PointerHandle},
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel, WeakOutput},
    reexports::{
        calloop::{EventLoop, Interest, Mode as PollMode, PostAction, RegistrationToken, generic::Generic},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            BindError, Client, DisplayHandle, ListeningSocket, Resource,
            backend::{ClientId, DisconnectReason},
        },
    },
    utils::{Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Serial, Size, Transform},
    wayland::{
        compositor::{SurfaceAttributes, TraversalAction, get_parent, with_surface_tree_downward},
        output::OutputGlobal,
        selection::{
            data_device::{
                SelectionRequestError, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_focus,
                set_data_device_selection,
            },
            primary_selection::set_primary_focus,
        },
        shell::xdg::ToplevelSurface,
        text_input::TextInputSeat,
    },
};

use crate::composition::{OutputCompositor, OutputGeometry};

use super::{
    ClientState, OperationError, OutputConfiguration, SpaceId, State, WaylandServer, WindowId,
    WindowMode, WindowModeAction, WlSurface,
    appearance::{AppearanceRenderer, Ring, RingElement},
    data_device::SelectionPayload,
    input_activity::InputSerials,
    overlay::{CARD, CARD_HOVER, OUTLINE, Overlay, OverlayGeometry, PANEL, color as overlay_color},
    scene::{SceneElement, SceneHit, WindowHit},
    text::LabelCache,
    titlebar::{TitlebarButtonKind, TitlebarPart, hit_test as titlebar_hit_test},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSpaceLifetime {
    Manual,
    OwnerConnection(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentViewMode {
    Detached,
    Preview,
    Observe,
    Takeover,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentViewViewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub output: Option<String>,
    pub radius: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentViewRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentViewOptions {
    pub space: Option<SpaceId>,
    pub mode: AgentViewMode,
    pub exclusive: bool,
    pub chrome: Option<bool>,
    pub viewport: Option<AgentViewViewport>,
    pub host_window: Option<WindowId>,
    pub host_connection: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentView {
    pub space: SpaceId,
    pub mode: AgentViewMode,
    pub exclusive: bool,
    pub chrome: bool,
    pub viewport: Option<AgentViewViewport>,
    pub host_window: Option<WindowId>,
    pub host_connection: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentChromeButton {
    ModeToggle,
    Close,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedAgentViewLayout {
    pub view: AgentView,
    pub output_identity: Option<WeakOutput>,
    pub output_name: Option<String>,
    pub output_bounds: Rectangle<f64, Logical>,
    pub frame_rect: Rectangle<f64, Logical>,
    pub content_rect: Rectangle<f64, Logical>,
    pub fit: f64,
    pub radius: i32,
    pub header_rect: Option<Rectangle<f64, Logical>>,
    pub mode_button: Option<Rectangle<f64, Logical>>,
    pub close_button: Option<Rectangle<f64, Logical>>,
    pub dim_area: Option<Rectangle<f64, Logical>>,
    pub host_window: Option<WindowId>,
}

pub const DEFAULT_AGENT_REFRESH_MILLIHERTZ: i32 = 60_000;
pub const MIN_AGENT_REFRESH_MILLIHERTZ: i32 = 1_000;
pub const MAX_AGENT_REFRESH_MILLIHERTZ: i32 = 1_000_000;

fn frame_interval_for_refresh(refresh_millihertz: i32) -> Duration {
    let rate = u64::try_from(refresh_millihertz)
        .unwrap_or(DEFAULT_AGENT_REFRESH_MILLIHERTZ as u64)
        .clamp(
            MIN_AGENT_REFRESH_MILLIHERTZ as u64,
            MAX_AGENT_REFRESH_MILLIHERTZ as u64,
        );
    Duration::from_nanos((1_000_000_000_000u64 + rate / 2) / rate)
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSpaceMeta {
    pub id: SpaceId,
    pub name: String,
    pub socket: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
    pub refresh_millihertz: i32,
    pub window_count: usize,
    pub lifetime: AgentSpaceLifetime,
    pub idle_timeout_secs: Option<u64>,
    pub view_mode: AgentViewMode,
    pub exclusive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentScreenshot {
    pub width: i32,
    pub height: i32,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentScreenshotClip {
    Full,
    Region(Rectangle<i32, Logical>),
    Window(WindowId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentWindowAction {
    Close,
    Move(Point<i32, Logical>),
    Resize(Size<i32, Logical>),
    SetMode(super::WindowMode),
}

#[derive(Debug)]
pub enum AgentClipboardRead {
    Empty {
        available_mimes: Vec<String>,
    },
    Immediate {
        mime: String,
        bytes: Vec<u8>,
        available_mimes: Vec<String>,
    },
    Pending {
        mime: String,
        read_fd: OwnedFd,
        available_mimes: Vec<String>,
    },
}

const TITLEBAR_DRAG_THRESHOLD: f64 = 4.0;
const TITLEBAR_DOUBLE_CLICK_MICROS: u64 = 400_000;
const TITLEBAR_DOUBLE_CLICK_DIST: f64 = 6.0;

#[derive(Debug, Clone)]
pub(super) enum AgentTitlebarPress {
    Button {
        window: WindowId,
        button: u32,
        kind: TitlebarButtonKind,
        inside: bool,
    },
    DragPending {
        window: WindowId,
        button: u32,
        start: Point<f64, Logical>,
    },
    Suppressed {
        button: u32,
    },
}

impl AgentTitlebarPress {
    fn button(&self) -> u32 {
        match *self {
            Self::Button { button, .. }
            | Self::DragPending { button, .. }
            | Self::Suppressed { button } => button,
        }
    }

    pub(super) fn pressed_button_for(&self, id: &WindowId) -> Option<TitlebarButtonKind> {
        match self {
            Self::Button {
                window,
                kind,
                inside: true,
                ..
            } if window == id => Some(*kind),
            _ => None,
        }
    }

    fn matches_window(&self, id: &WindowId) -> bool {
        match self {
            Self::Button { window, .. } | Self::DragPending { window, .. } => window == id,
            Self::Suppressed { .. } => false,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct AgentWindowInteraction {
    pub(super) window: WindowId,
    pub(super) button: u32,
    pub(super) start: Point<f64, Logical>,
    pub(super) initial: Rectangle<i32, Logical>,
    pub(super) edges: Option<xdg_toplevel::ResizeEdge>,
    pub(super) restoring_maximized: bool,
}

pub(super) struct AgentRuntime {
    pub(super) space: SpaceId,
    pub(super) output: Output,
    output_global: Option<OutputGlobal>,
    pub(super) configuration: OutputConfiguration,
    pub(super) seat: Seat<State>,
    pub(super) pointer: PointerHandle<State>,
    pub(super) keyboard: KeyboardHandle<State>,
    pub(super) focused_window: Option<WindowId>,
    pub(super) popup_grab: Option<super::popup::PopupGrab>,
    pub(super) hovered_titlebar: Option<(WindowId, TitlebarPart)>,
    pub(super) titlebar_press: Option<AgentTitlebarPress>,
    pub(super) last_titlebar_click: Option<(WindowId, InputTime, Point<f64, Logical>)>,
    pub(super) interaction: Option<AgentWindowInteraction>,
    pub(super) pending_activation: Option<(WindowId, Instant)>,
    pub(super) input_serials: InputSerials,
    clients: Vec<ClientId>,
    socket_token: Option<RegistrationToken>,
    socket_path: Option<PathBuf>,
    pub(super) lifetime: AgentSpaceLifetime,
    pub(super) idle_timeout_secs: Option<u64>,
    pub(super) last_activity: Instant,
    pub(super) last_frame_callback: Option<Instant>,
    pub(super) commit_generation: u64,
    pub(super) last_input_at: Option<Instant>,
    pub(super) last_input_commit_generation: u64,
    pub(super) clipboard_mimes: Vec<String>,
}

pub(super) struct AgentSpaces {
    display: DisplayHandle,
    loop_: Option<EventLoop<'static, Vec<(UnixStream, SpaceId)>>>,
    listener_count: usize,
    pub(super) runtimes: HashMap<SpaceId, AgentRuntime>,
    pub(super) view: Option<AgentView>,
    pub(super) view_revision: CommitCounter,
    pub(super) hovered_button: Option<AgentChromeButton>,
    pub(super) takeover_pressed_buttons: HashMap<u32, SpaceId>,
    preview_bg_id: Id,
    preview_border_id: Id,
    view_backdrop_id: Id,
    view_fullscreen_bg_id: Id,
    view_focus_ring_id: Id,
    view_header_id: Id,
    view_mode_btn_id: Id,
    view_close_btn_id: Id,
    view_cursor_ring_id: Id,
    view_cursor_dot_id: Id,
    header_label: RefCell<LabelCache>,
    mode_label: RefCell<LabelCache>,
    close_label: RefCell<LabelCache>,
    empty_label: RefCell<LabelCache>,
}

impl AgentSpaces {
    pub(super) fn new(display: &DisplayHandle) -> io::Result<Self> {
        Ok(Self {
            display: display.clone(),
            loop_: Some(EventLoop::try_new()?),
            listener_count: 0,
            runtimes: HashMap::new(),
            view: None,
            view_revision: CommitCounter::default(),
            hovered_button: None,
            takeover_pressed_buttons: HashMap::new(),
            preview_bg_id: Id::new(),
            preview_border_id: Id::new(),
            view_backdrop_id: Id::new(),
            view_fullscreen_bg_id: Id::new(),
            view_focus_ring_id: Id::new(),
            view_header_id: Id::new(),
            view_mode_btn_id: Id::new(),
            view_close_btn_id: Id::new(),
            view_cursor_ring_id: Id::new(),
            view_cursor_dot_id: Id::new(),
            header_label: RefCell::new(LabelCache::default()),
            mode_label: RefCell::new(LabelCache::default()),
            close_label: RefCell::new(LabelCache::default()),
            empty_label: RefCell::new(LabelCache::default()),
        })
    }

    pub(super) fn clear_view(&mut self) {
        self.view = None;
        self.hovered_button = None;
        self.takeover_pressed_buttons.clear();
        self.view_revision.increment();
    }

    pub(super) fn has_live_output(&self, identity: &WeakOutput) -> bool {
        self.runtimes
            .values()
            .any(|runtime| runtime.output == *identity && runtime.output_global.is_some())
    }

    pub(super) fn touch(&mut self, space: SpaceId) {
        if let Some(runtime) = self.runtimes.get_mut(&space) {
            runtime.last_activity = Instant::now();
        }
        if self.view.as_ref().is_some_and(|view| view.space == space) {
            self.view_revision.increment();
        }
    }

    pub(super) fn note_input(&mut self, space: SpaceId) {
        let now = Instant::now();
        if let Some(runtime) = self.runtimes.get_mut(&space) {
            runtime.last_activity = now;
            runtime.last_input_at = Some(now);
            runtime.last_input_commit_generation = runtime.commit_generation;
        }
        if self.view.as_ref().is_some_and(|view| view.space == space) {
            self.view_revision.increment();
        }
    }

    pub(super) fn stop(&mut self, transport: &super::transport::Transport) -> io::Result<()> {
        if let Some(loop_) = self.loop_.take() {
            transport.unwatch(loop_.as_fd())?;
        }
        Ok(())
    }

    pub(super) fn contains(&self, space: SpaceId) -> bool {
        self.runtimes.contains_key(&space)
    }

    pub(super) fn space_for_seat(&self, seat: &Seat<State>) -> Option<SpaceId> {
        self.runtimes
            .values()
            .find(|runtime| &runtime.seat == seat)
            .map(|runtime| runtime.space)
    }

    pub(super) fn output(&self, space: SpaceId) -> Option<Output> {
        self.runtimes.get(&space).map(|runtime| runtime.output.clone())
    }

    pub(super) fn configuration(&self, space: SpaceId) -> Option<OutputConfiguration> {
        self.runtimes.get(&space).map(|runtime| runtime.configuration)
    }

    pub(super) fn work_area(&self, space: SpaceId) -> Option<Size<i32, Logical>> {
        self.runtimes
            .get(&space)
            .map(|runtime| runtime.configuration.bounds().size.to_i32_round())
    }

    pub(super) fn clear_focus_if(&mut self, space: SpaceId, window: &WindowId) {
        if let Some(runtime) = self.runtimes.get_mut(&space)
            && runtime.focused_window.as_ref() == Some(window)
        {
            runtime.focused_window = None;
        }
    }

    pub(super) fn set_agent_clipboard_mimes(&mut self, seat: &Seat<State>, mimes: Vec<String>) {
        if let Some(runtime) = self
            .runtimes
            .values_mut()
            .find(|runtime| &runtime.seat == seat)
        {
            runtime.clipboard_mimes = mimes;
            runtime.last_activity = Instant::now();
        }
    }

    pub(super) fn retire_clients(&mut self, disconnected: &[ClientId]) {
        for runtime in self.runtimes.values_mut() {
            runtime.clients.retain(|id| !disconnected.contains(id));
        }
    }

    pub(super) fn create_runtime(
        &mut self,
        seats: &mut SeatState<State>,
        space: SpaceId,
        size: Size<i32, Physical>,
        scale: f64,
        refresh_millihertz: i32,
        repeat: (i32, i32),
    ) {
        assert!(size.w > 0 && size.h > 0);
        assert!(scale.is_finite() && scale > 0.0);
        assert!(
            (MIN_AGENT_REFRESH_MILLIHERTZ..=MAX_AGENT_REFRESH_MILLIHERTZ)
                .contains(&refresh_millihertz)
        );
        let configuration = OutputConfiguration {
            size,
            refresh_millihertz,
            scale,
            location: (0, 0).into(),
            transform: Transform::Normal,
        };
        let output = Output::new_with_description(
            format!("afar-agent-output-{}", space.raw()),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Afar".into(),
                model: "AgentVirtual".into(),
                serial_number: String::new(),
            },
            format!("Afar Agent Virtual Output ({})", space.raw()),
        );
        let mode = Mode {
            size,
            refresh: refresh_millihertz,
        };
        output.set_preferred(mode);
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(scale)),
            Some((0, 0).into()),
        );
        let output_global = output.create_global_with_handle_and_filter::<State, _>(
            &self.display,
            move |client| ClientState::space(client) == Some(space),
        );
        let mut seat = seats.new_wl_seat_with_filter(
            &self.display,
            format!("afar-agent-seat-{}", space.raw()),
            move |client| ClientState::space(client) == Some(space),
        );
        let pointer = seat.add_pointer();
        let keyboard = seat
            .add_keyboard(XkbConfig::default(), repeat.1, repeat.0)
            .expect("default keyboard layout initializes agent seat");
        seat.text_input().set_compositor_input_method(true);
        self.runtimes.insert(
            space,
            AgentRuntime {
                space,
                output,
                output_global: Some(output_global),
                configuration,
                seat,
                pointer,
                keyboard,
                focused_window: None,
                popup_grab: None,
                hovered_titlebar: None,
                titlebar_press: None,
                last_titlebar_click: None,
                interaction: None,
                pending_activation: None,
                input_serials: InputSerials::default(),
                clients: Vec::new(),
                socket_token: None,
                socket_path: None,
                lifetime: AgentSpaceLifetime::Manual,
                idle_timeout_secs: None,
                last_activity: Instant::now(),
                last_frame_callback: None,
                commit_generation: 0,
                last_input_at: None,
                last_input_commit_generation: 0,
                clipboard_mimes: Vec::new(),
            },
        );
    }
}

impl AsFd for AgentSpaces {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.loop_
            .as_ref()
            .expect("agent spaces listener loop is active")
            .as_fd()
    }
}

impl State {
    pub(super) fn allow_agent_selection(
        &self,
        seat: &Seat<Self>,
        serial: smithay::utils::Serial,
    ) -> bool {
        let Some(runtime) = self
            .agent_spaces
            .runtimes
            .values()
            .find(|runtime| &runtime.seat == seat)
        else {
            return false;
        };
        let Some(focus) = runtime.keyboard.current_focus().filter(|surface| {
            surface
                .client()
                .is_some_and(|client| ClientState::space(&client) == Some(runtime.space))
        }) else {
            return false;
        };
        runtime.keyboard.last_enter() == Some(serial)
            || (runtime
                .pointer
                .current_focus()
                .is_some_and(|surface| surface.id().same_client_as(&focus.id()))
                && runtime.pointer.last_enter() == Some(serial)
                && runtime
                    .keyboard
                    .last_enter()
                    .is_some_and(|enter| serial >= enter))
            || runtime.input_serials.delivered(serial, &focus.id()).is_some()
    }

    fn agent_scene_hit(&self, space: SpaceId, point: Point<f64, Logical>) -> Option<SceneHit> {
        let runtime = self.agent_spaces.runtimes.get(&space)?;
        let identity = runtime.output.downgrade();
        let hit = self.visit_windows_in_space(space, Some(&identity), |node| {
            self.hit_test_tree(node, point, None, false, &mut None)
        });
        hit.break_value().flatten()
    }

    fn agent_surface_under(
        &self,
        space: SpaceId,
        point: Point<f64, Logical>,
    ) -> Option<super::scene::SurfaceHit> {
        match self.agent_scene_hit(space, point)? {
            SceneHit::Surface(hit) => Some(hit),
            SceneHit::Tab(_) | SceneHit::Titlebar { .. } => None,
        }
    }

    fn clear_agent_titlebar_fields(runtime: &mut AgentRuntime, id: &WindowId) {
        if runtime
            .hovered_titlebar
            .as_ref()
            .is_some_and(|(win, _)| win == id)
        {
            runtime.hovered_titlebar = None;
        }
        if runtime
            .titlebar_press
            .as_ref()
            .is_some_and(|press| press.matches_window(id))
        {
            runtime.titlebar_press = None;
        }
        if runtime
            .last_titlebar_click
            .as_ref()
            .is_some_and(|(win, _, _)| win == id)
        {
            runtime.last_titlebar_click = None;
        }
        if runtime
            .pending_activation
            .as_ref()
            .is_some_and(|(win, _)| win == id)
        {
            runtime.pending_activation = None;
        }
    }

    pub(super) fn clear_agent_titlebar_state(&mut self, id: &WindowId) {
        for runtime in self.agent_spaces.runtimes.values_mut() {
            Self::clear_agent_titlebar_fields(runtime, id);
        }
    }

    pub(super) fn clear_agent_interaction_only(&mut self, space: SpaceId, id: &WindowId) {
        let should_clear = self
            .agent_spaces
            .runtimes
            .get(&space)
            .and_then(|runtime| runtime.interaction.as_ref())
            .is_some_and(|interaction| &interaction.window == id);
        if should_clear {
            self.finish_agent_interaction(space);
        }
    }

    pub(super) fn clear_agent_window_interaction_state(&mut self, space: SpaceId, id: &WindowId) {
        self.clear_agent_interaction_only(space, id);
        if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
            Self::clear_agent_titlebar_fields(runtime, id);
        }
    }

    pub(super) fn agent_window_geometry_busy(&self, id: &WindowId) -> bool {
        self.agent_spaces.runtimes.values().any(|runtime| {
            runtime
                .interaction
                .as_ref()
                .is_some_and(|interaction| &interaction.window == id)
                || runtime
                    .popup_grab
                    .as_ref()
                    .is_some_and(|grab| grab.owner().window() == Some(id))
        })
    }

    fn clamp_agent_move_loc(
        area: Size<i32, Logical>,
        win_size: Size<i32, Logical>,
        requested: Point<i32, Logical>,
    ) -> Point<i32, Logical> {
        let min_x = -(win_size.w - 48).max(0);
        let max_x = (area.w - 48).max(min_x);
        let max_y = (area.h - 24).max(0);
        Point::from((
            requested.x.clamp(min_x, max_x),
            requested.y.clamp(0, max_y),
        ))
    }

    pub(super) fn start_agent_window_interaction(
        &mut self,
        space: SpaceId,
        target: &WindowId,
        button: u32,
        start: Point<f64, Logical>,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) -> bool {
        if self.session_lock.active() || edge == Some(xdg_toplevel::ResizeEdge::None) {
            return false;
        }
        let Some(runtime) = self.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        if runtime.popup_grab.is_some() || runtime.interaction.is_some() {
            return false;
        }
        let Some(window) = self.window(target).filter(|window| {
            window.space == space
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && window.native().is_some()
                && ((window.accepts_normal_operation() && edge.is_some())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && (window.accepts_maximized_move() || window.accepts_normal_operation())))
        }) else {
            return false;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let restoring_maximized = edge.is_none() && window.accepts_maximized_move();
        if let Some(edge) = edge
            && !self.begin_native_resize(target, initial, edge)
        {
            return false;
        }
        if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
            runtime.hovered_titlebar = None;
            runtime.titlebar_press = None;
            runtime.interaction = Some(AgentWindowInteraction {
                window: target.clone(),
                button,
                start,
                initial,
                edges: edge,
                restoring_maximized,
            });
        }
        self.output_update = true;
        self.agent_spaces.touch(space);
        true
    }

    pub(super) fn agent_interaction_motion(
        &mut self,
        space: SpaceId,
        location: Point<f64, Logical>,
    ) {
        let Some(interaction) = self
            .agent_spaces
            .runtimes
            .get(&space)
            .and_then(|runtime| runtime.interaction.clone())
        else {
            return;
        };
        let Some(area) = self
            .agent_spaces
            .configuration(space)
            .map(|config| config.bounds().size.to_i32_round())
        else {
            return;
        };
        let Some(window) = self.window(&interaction.window).filter(|window| {
            window.space == space
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && window.native().is_some()
        }) else {
            self.finish_agent_interaction(space);
            return;
        };
        if let Some(edge) = interaction.edges {
            let delta = location - interaction.start;
            let raw = edge as u32;
            let left = raw & 4 != 0;
            let top = raw & 1 != 0;
            let horiz = raw & 12 != 0;
            let vert = raw & 3 != 0;
            let mut size = interaction.initial.size;
            if horiz {
                size.w = (f64::from(size.w) + if left { -delta.x } else { delta.x }).round() as i32;
            }
            if vert {
                size.h = (f64::from(size.h) + if top { -delta.y } else { delta.y }).round() as i32;
            }
            size = (size.w.max(1), size.h.max(1)).into();
            self.update_native_resize(&interaction.window, size);
            self.agent_spaces.touch(space);
            return;
        }
        if interaction.restoring_maximized {
            let delta = location - interaction.start;
            if delta.x.abs().max(delta.y.abs()) < TITLEBAR_DRAG_THRESHOLD {
                return;
            }
            let fraction_x = ((interaction.start.x - f64::from(interaction.initial.loc.x))
                / f64::from(interaction.initial.size.w.max(1)))
            .clamp(0.0, 1.0);
            let grab_y = (interaction.start.y - f64::from(interaction.initial.loc.y)).max(0.0);
            let native = window.native().unwrap().clone();
            let normal_size = window
                .mode
                .normal_size
                .or_else(|| window.geometry().map(|g| g.size))
                .unwrap_or(interaction.initial.size);
            self.request_mode(native, Some(false), None, false);
            let requested = Point::from((
                (location.x - fraction_x * f64::from(normal_size.w.max(1))).round() as i32,
                (location.y - grab_y).round() as i32,
            ));
            let clamped_loc = Self::clamp_agent_move_loc(area, normal_size, requested);
            if let Some(window) = self.windows.get_mut(&interaction.window.surface) {
                window.place_mode(clamped_loc);
            }
            if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space)
                && let Some(active) = &mut runtime.interaction
            {
                active.restoring_maximized = false;
                active.initial.loc = clamped_loc;
                active.initial.size = normal_size;
                active.start = location;
            }
            let surface = interaction.window.surface.clone();
            self.refresh_root_popups(&surface);
            self.agent_spaces.touch(space);
            self.output_update = true;
            return;
        }
        let win_size = window.geometry().map_or(interaction.initial.size, |g| g.size);
        let delta = location - interaction.start;
        let requested = (interaction.initial.loc.to_f64() + delta).to_i32_round();
        let clamped_loc = Self::clamp_agent_move_loc(area, win_size, requested);
        if let Some(window) = self.windows.get_mut(&interaction.window.surface) {
            window.place_mode(clamped_loc);
        }
        self.refresh_root_popups(&interaction.window.surface);
        self.agent_spaces.touch(space);
        self.output_update = true;
    }

    pub(super) fn finish_agent_interaction(&mut self, space: SpaceId) {
        let Some(interaction) = self
            .agent_spaces
            .runtimes
            .get_mut(&space)
            .and_then(|runtime| runtime.interaction.take())
        else {
            return;
        };
        if interaction.edges.is_some() {
            self.finish_native_resize(&interaction.window);
        }
        self.agent_spaces.touch(space);
        self.output_update = true;
    }

    pub(super) fn begin_agent_interaction(
        &mut self,
        space: SpaceId,
        native: ToplevelSurface,
        serial: Serial,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) {
        let Some(runtime) = self.agent_spaces.runtimes.get(&space) else {
            return;
        };
        if runtime.interaction.is_some()
            || runtime.popup_grab.is_some()
            || self.session_lock.active()
            || edge == Some(xdg_toplevel::ResizeEdge::None)
        {
            return;
        }
        let pointer = runtime.pointer.clone();
        let Some(start) = pointer
            .has_grab(serial)
            .then(|| pointer.grab_start_data())
            .flatten()
            .filter(|start| pointer.is_button_pressed(start.button) && start.focus.is_some())
        else {
            log::warn!(target: "afar::interaction", "Agent client operation rejected: serial has no held pointer press");
            return;
        };
        let location = pointer.current_location();
        let mut root = start.focus.as_ref().unwrap().0.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if root != *native.wl_surface() {
            return;
        }
        let Some(id) = self
            .windows
            .get(&root.id())
            .filter(|window| window.space == space && window.native() == Some(&native))
            .map(|window| window.id.clone())
        else {
            return;
        };
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::now(),
            },
        );
        pointer.frame(self);
        self.start_agent_window_interaction(space, &id, start.button, location, edge);
    }

    pub(super) fn forward_key_to_agent_space(
        &mut self,
        space: SpaceId,
        key: Keycode,
        state: KeyState,
        serial: smithay::utils::Serial,
        time: InputTime,
    ) -> bool {
        let Some(runtime) = self.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let keyboard = runtime.keyboard.clone();
        if let Some(focus) = keyboard.current_focus()
            && let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space)
        {
            runtime.input_serials.record(
                usize::from(state == KeyState::Released),
                serial,
                focus.id(),
            );
        }
        keyboard.input(self, key, state, serial, time, |_, _, _| {
            FilterResult::<()>::Forward
        });
        self.agent_spaces.note_input(space);
        self.output_update = true;
        true
    }

    pub(super) fn note_agent_space_commit(&mut self, surface: &super::WlSurface) {
        if self.agent_spaces.runtimes.is_empty() {
            return;
        }
        let Some(space) = self
            .surface_owner(surface)
            .and_then(|owner| owner.window().cloned())
            .and_then(|id| self.windows.get(&id.surface))
            .filter(|window| window.mapped)
            .map(|window| window.space)
        else {
            return;
        };
        if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
            runtime.commit_generation = runtime.commit_generation.wrapping_add(1);
        }
    }

    pub(super) fn set_agent_space_focus(
        &mut self,
        space: SpaceId,
        target: Option<&WindowId>,
        raise: bool,
    ) -> bool {
        if self.session_lock.active() {
            return false;
        }
        if !self.agent_spaces.runtimes.contains_key(&space) {
            return false;
        }
        if let Some(id) = target
            && self
                .window(id)
                .is_some_and(|w| w.mapped && w.space == space && w.surface().is_alive() && w.is_minimized())
        {
            self.set_window_minimized(id, false);
        }
        let resolved_target = match target {
            Some(id) => {
                let Some(resolved) = self.agent_keyboard_target(space, id) else {
                    return false;
                };
                Some(resolved)
            }
            None => None,
        };
        let runtime = self.agent_spaces.runtimes.get(&space).unwrap();
        let previous = runtime.focused_window.clone();
        let seat = runtime.seat.clone();
        let keyboard = runtime.keyboard.clone();
        let (target_id, surface) = match resolved_target {
            Some(ref id) => {
                let window = self.window(id).unwrap();
                (Some(window.id.clone()), Some(window.surface().clone()))
            }
            None => (None, None),
        };
        let raised = if raise && let Some(next_id) = &target_id {
            self.raise_window_branch(&next_id.surface)
        } else {
            false
        };
        if previous == target_id && keyboard.current_focus() == surface {
            if raised {
                self.agent_spaces.touch(space);
                self.output_update = true;
            }
            return raised;
        }
        if let Some(prev_id) = &previous
            && self.window(prev_id).is_some()
        {
            self.set_window_activation(prev_id, false);
        }
        if let Some(next_id) = &target_id {
            self.set_window_activation(next_id, true);
        }
        let client = surface.as_ref().and_then(Resource::client);
        let display = self.data_device.display.clone();
        set_data_device_focus::<State>(&display, &seat, client.clone());
        set_primary_focus::<State>(&display, &seat, client);
        if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
            runtime.input_serials.focus(surface.as_ref());
            runtime.focused_window = target_id;
        }
        keyboard.set_focus(self, surface.clone(), SERIAL_COUNTER.next_serial());
        let text_input = seat.text_input();
        text_input.leave();
        text_input.set_focus(surface.clone());
        if surface.is_some() {
            text_input.enter();
        }
        self.agent_spaces.touch(space);
        self.output_update = true;
        true
    }

    pub(super) fn agent_focus_fallback(
        &self,
        space: SpaceId,
        excluding: &WindowId,
    ) -> Option<WindowId> {
        let parent = self
            .windows
            .get(&excluding.surface)
            .and_then(|window| window.parent.clone())
            .filter(|parent_id| {
                parent_id != excluding
                    && self.windows.get(&parent_id.surface).is_some_and(|w| {
                        w.mapped && !w.is_minimized() && w.space == space && w.surface().is_alive()
                    })
            });
        parent.or_else(|| {
            self.stacking
                .iter()
                .rev()
                .filter_map(|candidate| self.windows.get(&candidate.surface))
                .find(|w| {
                    w.id != *excluding
                        && w.mapped
                        && !w.is_minimized()
                        && w.space == space
                        && w.surface().is_alive()
                })
                .map(|w| w.id.clone())
        })
    }

    pub(super) fn retire_agent_window(
        &mut self,
        space: SpaceId,
        id: &WindowId,
        surface: &WlSurface,
    ) {
        self.clear_agent_window_interaction_state(space, id);
        self.dismiss_root_popups(&id.surface);
        if let Some(runtime) = self.agent_spaces.runtimes.get(&space) {
            let output = runtime.output.clone();
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surf, _, _| output.leave(surf),
                |_, _, _| true,
            );
        }
        let was_focused = self.agent_spaces.runtimes.get(&space).is_some_and(|runtime| {
            runtime.focused_window.as_ref() == Some(id)
                || runtime
                    .keyboard
                    .current_focus()
                    .as_ref()
                    .is_some_and(|surf| surf.id() == id.surface)
        });
        if was_focused && self.agent_spaces.contains(space) {
            let fallback = self.agent_focus_fallback(space, id);
            self.set_agent_space_focus(space, fallback.as_ref(), false);
        } else {
            self.agent_spaces.clear_focus_if(space, id);
        }
    }
}

fn fit_rect(
    container: Rectangle<f64, Logical>,
    content: Size<f64, Logical>,
) -> Option<(Rectangle<f64, Logical>, f64)> {
    if container.size.w <= 0.0 || container.size.h <= 0.0 || content.w <= 0.0 || content.h <= 0.0 {
        return None;
    }
    let fit = (container.size.w / content.w).min(container.size.h / content.h);
    if !fit.is_finite() || fit <= 0.0 {
        return None;
    }
    let size = content.upscale(fit);
    let loc = container.loc + ((container.size - size) / 2.0).to_point();
    Some((Rectangle::new(loc, size), fit))
}

struct ChromeHeaderRects {
    header: Rectangle<f64, Logical>,
    mode_button: Option<Rectangle<f64, Logical>>,
    close_button: Rectangle<f64, Logical>,
    content_slot: Rectangle<f64, Logical>,
}

fn chrome_header_rects(frame: Rectangle<f64, Logical>, mode: AgentViewMode) -> ChromeHeaderRects {
    let preferred: f64 = if mode == AgentViewMode::Preview {
        if frame.size.h >= 200.0 { 28.0 } else { 18.0 }
    } else if frame.size.h >= 180.0 {
        34.0
    } else {
        16.0
    };
    let header_h = preferred.min((frame.size.h - 12.0).max(0.0));
    let header = Rectangle::new(frame.loc, (frame.size.w, header_h).into());
    let content_slot = Rectangle::new(
        (frame.loc.x, frame.loc.y + header_h).into(),
        (frame.size.w, (frame.size.h - header_h).max(1.0)).into(),
    );
    let pad = (header_h * 0.16).clamp(2.0, 6.0);
    let btn_h = (header_h - pad * 2.0).max(10.0);
    let close_w = btn_h.max(18.0).min(frame.size.w * 0.25);
    let close_button = Rectangle::new(
        (frame.loc.x + frame.size.w - pad - close_w, frame.loc.y + pad).into(),
        (close_w, btn_h).into(),
    );
    let mode_button = (frame.size.w >= 160.0 && header_h >= 20.0).then(|| {
        let mode_w: f64 = if mode == AgentViewMode::Preview {
            68.0
        } else {
            76.0
        };
        let mode_w = mode_w.min(((frame.size.w - close_w - pad * 3.0) * 0.42).max(24.0));
        Rectangle::new(
            (close_button.loc.x - pad - mode_w, frame.loc.y + pad).into(),
            (mode_w, btn_h).into(),
        )
    });
    ChromeHeaderRects {
        header,
        mode_button,
        close_button,
        content_slot,
    }
}

impl State {
    pub(super) fn resolve_agent_view_layout(
        &self,
        target: Option<OutputConfiguration>,
        use_visual: bool,
    ) -> Option<ResolvedAgentViewLayout> {
        let view = self.agent_spaces.view.as_ref()?.clone();
        if view.mode == AgentViewMode::Detached {
            return None;
        }
        let runtime = self.agent_spaces.runtimes.get(&view.space)?;
        let agent_size = runtime.configuration.bounds().size;

        if let Some(host_id) = view.host_window.clone() {
            let win = self.window(&host_id)?;
            if !win.mapped
                || win.is_minimized()
                || self.tab_hidden(win)
                || win.space != self.spaces.active()
            {
                return None;
            }
            if win.output.is_none() && !self.outputs.is_empty() {
                return None;
            }
            let output_ref = self.window_output(win);
            let output_identity = output_ref.map(|output| output.output.downgrade());
            let output_name = output_ref.map(|output| output.output.name());
            let output_bounds = target
                .or_else(|| output_ref.map(|output| output.configuration))
                .map(|config| config.bounds())
                .unwrap_or_else(|| Rectangle::new((0.0, 0.0).into(), agent_size));
            let (host_loc, host_size, win_scale) = if use_visual {
                if win.has_dock_opening() {
                    return None;
                }
                (
                    win.visual_location(),
                    win.displayed_size()?,
                    win.content_scale(),
                )
            } else {
                (
                    win.location()?.to_f64(),
                    win.geometry()?.size.to_f64(),
                    (1.0, 1.0).into(),
                )
            };
            let titlebar_h = f64::from(win.titlebar_height) * win_scale.y;
            let client_top = host_loc.y + titlebar_h;
            let (mut frame_rect, radius) = if let Some(vp) = &view.viewport {
                (
                    Rectangle::new(
                        (
                            host_loc.x + vp.x * win_scale.x,
                            host_loc.y + vp.y * win_scale.y,
                        )
                            .into(),
                        (vp.width * win_scale.x, vp.height * win_scale.y).into(),
                    ),
                    vp.radius,
                )
            } else {
                (
                    Rectangle::new(
                        (host_loc.x, client_top).into(),
                        (host_size.w, (host_size.h - titlebar_h).max(1.0)).into(),
                    ),
                    i32::try_from(self.appearance.corner_radius).unwrap_or(0),
                )
            };
            if frame_rect.loc.y < client_top {
                let trim = client_top - frame_rect.loc.y;
                frame_rect.loc.y = client_top;
                frame_rect.size.h = (frame_rect.size.h - trim).max(1.0);
            }
            let (header_rect, mode_button, close_button, content_slot) = if view.chrome {
                let rects = chrome_header_rects(frame_rect, view.mode);
                (
                    Some(rects.header),
                    rects.mode_button,
                    Some(rects.close_button),
                    rects.content_slot,
                )
            } else {
                (None, None, None, frame_rect)
            };
            let (content_rect, fit) = fit_rect(content_slot, agent_size)?;
            return Some(ResolvedAgentViewLayout {
                view,
                output_identity,
                output_name,
                output_bounds,
                frame_rect,
                content_rect,
                fit,
                radius,
                header_rect,
                mode_button,
                close_button,
                dim_area: None,
                host_window: Some(host_id),
            });
        }

        let output_ref = if let Some(name) = view
            .viewport
            .as_ref()
            .and_then(|vp| vp.output.as_deref())
        {
            self.outputs
                .iter()
                .find(|output| output.output.name() == name)
        } else {
            self.outputs.focused()
        };
        if view.viewport.as_ref().is_some_and(|vp| vp.output.is_some()) && output_ref.is_none() {
            return None;
        }
        let output_identity = output_ref.map(|output| output.output.downgrade());
        let output_name = output_ref.map(|output| output.output.name());
        let output_bounds = output_ref
            .map(|output| output.configuration.bounds())
            .or_else(|| target.map(|config| config.bounds()))
            .unwrap_or_else(|| Rectangle::new((0.0, 0.0).into(), agent_size));
        let work_area = output_ref
            .map(|output| output.work_area.to_f64())
            .unwrap_or(output_bounds);

        if let Some(vp) = &view.viewport {
            let radius = vp.radius;
            let frame_rect = Rectangle::new(
                (output_bounds.loc.x + vp.x, output_bounds.loc.y + vp.y).into(),
                (vp.width, vp.height).into(),
            );
            let (header_rect, mode_button, close_button, content_slot) = if view.chrome {
                let rects = chrome_header_rects(frame_rect, view.mode);
                (
                    Some(rects.header),
                    rects.mode_button,
                    Some(rects.close_button),
                    rects.content_slot,
                )
            } else {
                (None, None, None, frame_rect)
            };
            let (content_rect, fit) = fit_rect(content_slot, agent_size)?;
            return Some(ResolvedAgentViewLayout {
                view,
                output_identity,
                output_name,
                output_bounds,
                frame_rect,
                content_rect,
                fit,
                radius,
                header_rect,
                mode_button,
                close_button,
                dim_area: None,
                host_window: None,
            });
        }

        match view.mode {
            AgentViewMode::Preview => {
                if work_area.size.w < 48.0 || work_area.size.h < 48.0 {
                    return None;
                }
                let margin = (work_area.size.w * 0.03).clamp(4.0, 20.0);
                let header_h = if !view.chrome {
                    0.0
                } else if work_area.size.h >= 240.0 {
                    28.0
                } else {
                    16.0
                };
                let max_w = (work_area.size.w * 0.30)
                    .clamp(32.0, 520.0)
                    .min((work_area.size.w - margin * 2.0).max(24.0));
                let max_h = ((work_area.size.h * 0.36)
                    .clamp(24.0, 340.0)
                    .min((work_area.size.h - margin * 2.0).max(24.0))
                    - header_h)
                    .max(12.0);
                let (fitted, fit) = fit_rect(
                    Rectangle::new((0.0, 0.0).into(), (max_w, max_h).into()),
                    agent_size,
                )?;
                let frame_w = fitted.size.w.max(if view.chrome && work_area.size.w >= 480.0 {
                    240.0
                } else {
                    fitted.size.w
                });
                let frame_size = Size::from((frame_w, fitted.size.h + header_h));
                let frame_loc = Point::from((
                    work_area.loc.x + work_area.size.w - frame_size.w - margin,
                    work_area.loc.y + work_area.size.h - frame_size.h - margin,
                ));
                let frame_rect = Rectangle::new(frame_loc, frame_size);
                let radius = if work_area.size.h >= 240.0 { 10 } else { 4 };
                let (header_rect, mode_button, close_button, content_slot) = if view.chrome {
                    let rects = chrome_header_rects(frame_rect, view.mode);
                    (
                        Some(rects.header),
                        rects.mode_button,
                        Some(rects.close_button),
                        rects.content_slot,
                    )
                } else {
                    (None, None, None, frame_rect)
                };
                let (content_rect, fit) = fit_rect(content_slot, agent_size).unwrap_or((
                    Rectangle::new(content_slot.loc, fitted.size),
                    fit,
                ));
                Some(ResolvedAgentViewLayout {
                    view,
                    output_identity,
                    output_name,
                    output_bounds,
                    frame_rect,
                    content_rect,
                    fit,
                    radius,
                    header_rect,
                    mode_button,
                    close_button,
                    dim_area: None,
                    host_window: None,
                })
            }
            AgentViewMode::Observe | AgentViewMode::Takeover => {
                let margin_x = (work_area.size.w * 0.08)
                    .clamp(8.0, 64.0)
                    .min(work_area.size.w * 0.15);
                let margin_y = (work_area.size.h * 0.08)
                    .clamp(6.0, 56.0)
                    .min(work_area.size.h * 0.15);
                let max_w = (work_area.size.w - margin_x * 2.0).max(24.0);
                let max_h = (work_area.size.h - margin_y * 2.0).max(24.0);
                let header_h = if !view.chrome {
                    0.0
                } else if max_h >= 180.0 {
                    34.0
                } else {
                    16.0
                };
                let max_content_h = (max_h - header_h).max(16.0);
                let (fitted, fit) = fit_rect(
                    Rectangle::new((0.0, 0.0).into(), (max_w, max_content_h).into()),
                    agent_size,
                )?;
                let min_chrome_w = if view.chrome && max_w >= 260.0 {
                    260.0
                } else {
                    0.0
                };
                let frame_size =
                    Size::from((fitted.size.w.max(min_chrome_w), fitted.size.h + header_h));
                let frame_loc = work_area.loc + ((work_area.size - frame_size) / 2.0).to_point();
                let frame_rect = Rectangle::new(frame_loc, frame_size);
                let radius = if max_h >= 180.0 { 12 } else { 4 };
                let (header_rect, mode_button, close_button, content_slot) = if view.chrome {
                    let rects = chrome_header_rects(frame_rect, view.mode);
                    (
                        Some(rects.header),
                        rects.mode_button,
                        Some(rects.close_button),
                        rects.content_slot,
                    )
                } else {
                    (None, None, None, frame_rect)
                };
                let (content_rect, fit) = fit_rect(content_slot, agent_size).unwrap_or((
                    Rectangle::new(content_slot.loc, fitted.size),
                    fit,
                ));
                Some(ResolvedAgentViewLayout {
                    view,
                    output_identity,
                    output_name,
                    output_bounds,
                    frame_rect,
                    content_rect,
                    fit,
                    radius,
                    header_rect,
                    mode_button,
                    close_button,
                    dim_area: Some(work_area),
                    host_window: None,
                })
            }
            AgentViewMode::Detached => None,
        }
    }

    pub(super) fn refresh_agent_view_hover(&mut self, location: Point<f64, Logical>) {
        if self.agent_spaces.view.is_none() {
            if self.agent_spaces.hovered_button.take().is_some() {
                self.output_update = true;
            }
            return;
        }
        if self.session_lock.active() || self.screenshot.is_active() {
            if self.agent_spaces.hovered_button.take().is_some() {
                self.output_update = true;
            }
            return;
        }
        let occluded_by_layer = matches!(
            self.scene_hit(location, None, false).0,
            Some(SceneHit::Surface(hit)) if hit.window.is_none()
        );
        let next = if occluded_by_layer {
            None
        } else if let Some(layout) = self.resolve_agent_view_layout(None, true) {
            if layout.close_button.is_some_and(|r| r.contains(location)) {
                Some(AgentChromeButton::Close)
            } else if layout.mode_button.is_some_and(|r| r.contains(location)) {
                Some(AgentChromeButton::ModeToggle)
            } else {
                None
            }
        } else {
            None
        };
        if self.agent_spaces.hovered_button != next {
            self.agent_spaces.hovered_button = next;
            self.agent_spaces.view_revision.increment();
            self.output_update = true;
        }
    }

    pub(super) fn agent_takeover_pointer_target(
        &self,
        location: Point<f64, Logical>,
        allow_outside_content: bool,
    ) -> Option<(SpaceId, Point<f64, Logical>)> {
        let layout = self.resolve_agent_view_layout(None, true)?;
        if layout.view.mode != AgentViewMode::Takeover {
            return None;
        }
        if !allow_outside_content && !layout.content_rect.contains(location) {
            return None;
        }
        let runtime = self.agent_spaces.runtimes.get(&layout.view.space)?;
        if !allow_outside_content {
            let hit = self.scene_hit(location, None, false).0;
            if let Some(ref host_id) = layout.host_window {
                match hit {
                    Some(SceneHit::Surface(h)) if h.window.as_ref() == Some(host_id) => {}
                    Some(_) => return None,
                    None => {
                        if !self
                            .windows
                            .get(&host_id.surface)
                            .and_then(|win| win.appearance_rect())
                            .is_some_and(|rect| rect.contains(location))
                        {
                            return None;
                        }
                    }
                }
            } else if matches!(hit, Some(SceneHit::Surface(_))) {
                return None;
            }
        }
        let raw = Point::from((
            (location.x - layout.content_rect.loc.x) / layout.fit,
            (location.y - layout.content_rect.loc.y) / layout.fit,
        ));
        Some((layout.view.space, runtime.configuration.clamp_input(raw)))
    }

    pub(super) fn release_agent_takeover_buttons(&mut self, time: InputTime) {
        let mut active_spaces = Vec::new();
        for runtime in self.agent_spaces.runtimes.values_mut() {
            if runtime.interaction.is_some() || runtime.titlebar_press.is_some() {
                runtime.titlebar_press = None;
                active_spaces.push(runtime.space);
            }
        }
        for space in active_spaces {
            self.finish_agent_interaction(space);
        }
        if self.agent_spaces.takeover_pressed_buttons.is_empty() {
            return;
        }
        let held: Vec<_> = self.agent_spaces.takeover_pressed_buttons.drain().collect();
        for (button, space) in held {
            let Some(pointer) = self
                .agent_spaces
                .runtimes
                .get(&space)
                .map(|runtime| runtime.pointer.clone())
            else {
                continue;
            };
            if pointer.is_button_pressed(button) {
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                        button,
                        state: ButtonState::Released,
                    },
                );
                pointer.frame(self);
            }
            self.agent_spaces.note_input(space);
        }
    }

    pub(super) fn release_agent_takeover_for_hidden_host(&mut self) {
        let should_demote = self
            .agent_spaces
            .view
            .as_ref()
            .is_some_and(|view| view.mode == AgentViewMode::Takeover && view.host_window.is_some())
            && self.resolve_agent_view_layout(None, false).is_none();
        if !should_demote {
            return;
        }
        self.release_agent_takeover_buttons(InputTime::now());
        if let Some(view) = &mut self.agent_spaces.view {
            view.mode = AgentViewMode::Observe;
            view.exclusive = false;
        }
        self.agent_spaces.hovered_button = None;
        self.agent_spaces.view_revision.increment();
        self.refresh_pointer(InputTime::now());
        self.output_update = true;
    }
}

impl WaylandServer {
    pub(super) fn handle_agent_view_click(&mut self, location: Point<f64, Logical>) -> bool {
        if self.session_locked() || self.state.screenshot.is_active() {
            return false;
        }
        let occluded_by_layer = matches!(
            self.state.scene_hit(location, None, false).0,
            Some(SceneHit::Surface(hit)) if hit.window.is_none()
        );
        if occluded_by_layer {
            return false;
        }
        let Some(layout) = self.state.resolve_agent_view_layout(None, true) else {
            return false;
        };
        if layout.close_button.is_some_and(|r| r.contains(location)) {
            let _ = self.set_agent_view(None, AgentViewMode::Detached, false);
            return true;
        }
        if layout.mode_button.is_some_and(|r| r.contains(location)) {
            let view = layout.view;
            let (next_mode, next_exclusive) = match view.mode {
                AgentViewMode::Preview | AgentViewMode::Observe => (AgentViewMode::Takeover, true),
                AgentViewMode::Takeover => (AgentViewMode::Observe, false),
                AgentViewMode::Detached => (AgentViewMode::Detached, false),
            };
            let _ = self.set_agent_view_options(AgentViewOptions {
                space: Some(view.space),
                mode: next_mode,
                exclusive: next_exclusive,
                chrome: Some(view.chrome),
                viewport: view.viewport,
                host_window: view.host_window,
                host_connection: view.host_connection,
            });
            return true;
        }
        if layout.header_rect.is_some_and(|r| r.contains(location)) {
            return true;
        }
        if layout.view.mode == AgentViewMode::Observe
            && layout.host_window.is_none()
            && layout.view.viewport.is_none()
            && layout.dim_area.is_some_and(|d| d.contains(location))
            && !layout.frame_rect.contains(location)
        {
            let _ = self.set_agent_view(None, AgentViewMode::Detached, false);
            return true;
        }
        false
    }
}

impl WaylandServer {
    pub(super) fn accept_agent_space_clients(&mut self) -> io::Result<()> {
        if self.state.agent_spaces.listener_count == 0 {
            return Ok(());
        }
        let Some(loop_) = self.state.agent_spaces.loop_.as_mut() else {
            return Ok(());
        };
        let mut arrivals = Vec::new();
        loop_.dispatch(Duration::ZERO, &mut arrivals)
            .map_err(io::Error::other)?;
        for (stream, space) in arrivals {
            if let Err(error) = self.insert_client_in_space(stream, space) {
                log::warn!("Cannot accept agent space Wayland connection: {error}");
            }
        }
        Ok(())
    }

    pub fn bind_agent_space_socket(
        &mut self,
        space: SpaceId,
        path: PathBuf,
    ) -> Result<(), BindError> {
        if !self.accepting_clients {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wayland server has shut down",
            )));
        }
        if !path.is_absolute() {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Agent space socket path must be absolute",
            )));
        }
        if !self.state.spaces.is_agent(space) || !self.state.agent_spaces.contains(space) {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "Target space is not an active agent space",
            )));
        }
        if self.state.agent_spaces.runtimes[&space].socket_token.is_some() {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Agent space already has a bound socket",
            )));
        }
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err(BindError::AlreadyInUse),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(BindError::Io(error)),
        }
        let socket = Generic::new(
            ListeningSocket::bind_absolute(path.clone())?,
            Interest::READ,
            PollMode::Level,
        );
        let loop_ = self
            .state
            .agent_spaces
            .loop_
            .as_ref()
            .ok_or_else(|| BindError::Io(io::Error::new(io::ErrorKind::NotConnected, "stopped")))?;
        let token = loop_
            .handle()
            .insert_source(socket, move |_, socket, arrivals| {
                if let Some(stream) = socket.accept()? {
                    arrivals.push((stream, space));
                }
                Ok(PostAction::Continue)
            })
            .map_err(|error| BindError::Io(io::Error::other(error.error)))?;
        let runtime = self.state.agent_spaces.runtimes.get_mut(&space).unwrap();
        runtime.socket_token = Some(token);
        runtime.socket_path = Some(path);
        self.state.agent_spaces.listener_count += 1;
        Ok(())
    }

    pub fn insert_client_in_space(
        &mut self,
        stream: UnixStream,
        space: SpaceId,
    ) -> io::Result<Client> {
        if !self.state.spaces.is_agent(space) || !self.state.agent_spaces.contains(space) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Target space is not an active agent space",
            ));
        }
        let client = self.insert_client_with_state(stream, None, Some(space))?;
        self.state
            .agent_spaces
            .runtimes
            .get_mut(&space)
            .unwrap()
            .clients
            .push(client.id());
        Ok(client)
    }

    pub fn agent_space_output(&self, space: SpaceId) -> Option<WeakOutput> {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)
            .map(|runtime| runtime.output.downgrade())
    }

    pub fn agent_space_configuration(&self, space: SpaceId) -> Option<OutputConfiguration> {
        self.state.agent_spaces.configuration(space)
    }

    pub fn is_agent_space(&self, space: SpaceId) -> bool {
        self.state.spaces.is_agent(space)
    }

    pub fn resize_agent_space(
        &mut self,
        space: SpaceId,
        size: Size<i32, Physical>,
        scale: Option<f64>,
        refresh_millihertz: Option<i32>,
    ) -> Result<(), OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        if size.w <= 0
            || size.h <= 0
            || scale.is_some_and(|s| !s.is_finite() || s <= 0.0)
            || refresh_millihertz.is_some_and(|r| {
                !(MIN_AGENT_REFRESH_MILLIHERTZ..=MAX_AGENT_REFRESH_MILLIHERTZ).contains(&r)
            })
        {
            return Err(OperationError::Unsupported);
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) else {
            return Err(OperationError::StaleTarget);
        };
        let old_size = runtime.configuration.size;
        let old_scale = runtime.configuration.scale;
        let old_refresh = runtime.configuration.refresh_millihertz;
        let new_scale = scale.unwrap_or(old_scale);
        let new_refresh = refresh_millihertz.unwrap_or(old_refresh);
        let geometry_changed = old_size != size || (old_scale - new_scale).abs() > f64::EPSILON;
        let refresh_changed = old_refresh != new_refresh;
        if !geometry_changed && !refresh_changed {
            return Ok(());
        }
        runtime.configuration.size = size;
        runtime.configuration.scale = new_scale;
        runtime.configuration.refresh_millihertz = new_refresh;
        if refresh_changed {
            runtime.last_frame_callback = None;
        }
        let mode = Mode {
            size,
            refresh: new_refresh,
        };
        let old_mode = Mode {
            size: old_size,
            refresh: old_refresh,
        };
        if mode != old_mode {
            runtime.output.delete_mode(old_mode);
            runtime.output.set_preferred(mode);
        }
        runtime.output.change_current_state(
            (mode != old_mode).then_some(mode),
            None,
            ((old_scale - new_scale).abs() > f64::EPSILON)
                .then_some(Scale::Fractional(new_scale)),
            None,
        );
        if geometry_changed {
            let backdrop_size = runtime.configuration.bounds().size.to_i32_ceil();
            let surfaces: Vec<_> = self
                .state
                .windows
                .values()
                .filter(|window| window.mapped && window.space == space)
                .map(|window| window.surface().clone())
                .collect();
            for surface in &surfaces {
                self.state.refresh_surface_tree_preferences(surface);
                if let Some(backdrop) = self
                    .state
                    .windows
                    .get_mut(&surface.id())
                    .and_then(|window| window.mode.backdrop.as_mut())
                {
                    backdrop.resize(backdrop_size);
                }
                self.state.configure_mode(&surface.id(), false, None);
                self.state.refresh_root_popups(&surface.id());
            }
        }
        self.state.agent_spaces.touch(space);
        if geometry_changed
            && self
                .state
                .agent_spaces
                .view
                .as_ref()
                .is_some_and(|view| view.space == space)
        {
            self.state.output_update = true;
        }
        let _ = self.flush();
        Ok(())
    }

    pub fn agent_space_window_action(
        &mut self,
        space: SpaceId,
        id: &WindowId,
        action: AgentWindowAction,
    ) -> Result<bool, OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        if !self.state.agent_spaces.contains(space) {
            return Err(OperationError::StaleTarget);
        }
        let Some(window) = self
            .window(id)
            .filter(|window| window.mapped && window.space == space && window.surface().is_alive())
        else {
            return Err(OperationError::StaleTarget);
        };
        let accepts_tab_collection = window.accepts_tab_collection();
        let accepts_floating = window.accepts_floating_operation();
        let applied = match action {
            AgentWindowAction::Close => self.close_window(id),
            AgentWindowAction::Move(location) => {
                if !accepts_floating {
                    return Err(OperationError::Unsupported);
                }
                self.place_window(id, location)
            }
            AgentWindowAction::Resize(size) => {
                if size.w <= 0 || size.h <= 0 || !accepts_floating {
                    return Err(OperationError::Unsupported);
                }
                self.configure_window(id, size).is_some()
            }
            AgentWindowAction::SetMode(mode) => {
                if !accepts_tab_collection || self.state.window_geometry_busy(id) {
                    return Err(OperationError::Unsupported);
                }
                let action = match mode {
                    super::WindowMode::Normal => super::window_mode::WindowModeAction::Restore,
                    super::WindowMode::Maximized => {
                        super::window_mode::WindowModeAction::SetMaximized(true)
                    }
                    super::WindowMode::Fullscreen => {
                        super::window_mode::WindowModeAction::SetFullscreen(true)
                    }
                };
                self.change_window_mode(id, action)
            }
        };
        self.state.agent_spaces.touch(space);
        if applied
            && self
                .state
                .agent_spaces
                .view
                .as_ref()
                .is_some_and(|view| view.space == space)
        {
            self.state.output_update = true;
        }
        let _ = self.flush();
        Ok(applied)
    }

    pub fn set_agent_space_lifetime(
        &mut self,
        space: SpaceId,
        lifetime: AgentSpaceLifetime,
        idle_timeout_secs: Option<u64>,
    ) -> bool {
        let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) else {
            return false;
        };
        runtime.lifetime = lifetime;
        runtime.idle_timeout_secs = idle_timeout_secs;
        runtime.last_activity = Instant::now();
        true
    }

    pub fn has_idle_timeout_agent_spaces(&self) -> bool {
        self.state
            .agent_spaces
            .runtimes
            .values()
            .any(|runtime| runtime.idle_timeout_secs.is_some())
    }

    pub fn agent_space_socket(&self, space: SpaceId) -> Option<&Path> {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)
            .and_then(|runtime| runtime.socket_path.as_deref())
    }

    pub fn agent_view(&self) -> Option<AgentView> {
        self.state.agent_spaces.view.clone()
    }

    pub fn set_agent_view(
        &mut self,
        space: Option<SpaceId>,
        mode: AgentViewMode,
        exclusive: bool,
    ) -> Result<Option<AgentView>, OperationError> {
        self.set_agent_view_options(AgentViewOptions {
            space,
            mode,
            exclusive,
            chrome: None,
            viewport: None,
            host_window: None,
            host_connection: None,
        })
    }

    pub fn set_agent_view_options(
        &mut self,
        options: AgentViewOptions,
    ) -> Result<Option<AgentView>, OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        let next = match options.mode {
            AgentViewMode::Detached => {
                if options.space.is_none()
                    || self
                        .state
                        .agent_spaces
                        .view
                        .as_ref()
                        .is_some_and(|view| Some(view.space) == options.space)
                {
                    None
                } else {
                    self.state.agent_spaces.view.clone()
                }
            }
            AgentViewMode::Preview | AgentViewMode::Observe | AgentViewMode::Takeover => {
                let Some(space) = options
                    .space
                    .filter(|id| self.state.agent_spaces.contains(*id))
                else {
                    return Err(OperationError::StaleTarget);
                };
                if let Some(vp) = &options.viewport {
                    if !vp.x.is_finite()
                        || !vp.y.is_finite()
                        || !vp.width.is_finite()
                        || !vp.height.is_finite()
                        || vp.width < 64.0
                        || vp.height < 64.0
                        || !(0..=32).contains(&vp.radius)
                    {
                        return Err(OperationError::Unsupported);
                    }
                    if options.host_window.is_none()
                        && let Some(name) = &vp.output
                        && !self
                            .state
                            .outputs
                            .iter()
                            .any(|output| output.output.name() == *name)
                    {
                        return Err(OperationError::StaleTarget);
                    }
                }
                if let Some(host_id) = &options.host_window {
                    let Some(window) = self.state.window(host_id) else {
                        return Err(OperationError::StaleTarget);
                    };
                    if !window.mapped || self.state.spaces.is_agent(window.space) {
                        return Err(OperationError::StaleTarget);
                    }
                }
                let chrome = options
                    .chrome
                    .unwrap_or(options.viewport.is_none() && options.host_window.is_none());
                self.state.agent_spaces.touch(space);
                Some(AgentView {
                    space,
                    mode: options.mode,
                    exclusive: options.mode == AgentViewMode::Takeover && options.exclusive,
                    chrome,
                    viewport: options.viewport,
                    host_window: options.host_window,
                    host_connection: options.host_connection,
                })
            }
        };
        if self.state.agent_spaces.view != next {
            let prev = self.state.agent_spaces.view.as_ref();
            let takeover_toggled = prev.is_some_and(|v| v.mode == AgentViewMode::Takeover)
                != next
                    .as_ref()
                    .is_some_and(|v| v.mode == AgentViewMode::Takeover);
            let left_takeover_target = prev.is_some_and(|prev| {
                prev.mode == AgentViewMode::Takeover
                    && next
                        .as_ref()
                        .is_none_or(|n| n.mode != AgentViewMode::Takeover || n.space != prev.space)
            });
            if left_takeover_target {
                self.state.release_agent_takeover_buttons(InputTime::now());
            }
            self.state.agent_spaces.hovered_button = None;
            self.state.agent_spaces.view = next;
            self.state.agent_spaces.view_revision.increment();
            if takeover_toggled {
                self.state.refresh_pointer(InputTime::now());
            }
            self.state.output_update = true;
        }
        Ok(self.state.agent_spaces.view.clone())
    }

    pub fn agent_view_content_rect(&self) -> Option<AgentViewRect> {
        let layout = self.state.resolve_agent_view_layout(None, false)?;
        Some(AgentViewRect {
            x: layout.content_rect.loc.x - layout.output_bounds.loc.x,
            y: layout.content_rect.loc.y - layout.output_bounds.loc.y,
            width: layout.content_rect.size.w,
            height: layout.content_rect.size.h,
            output: layout.output_name,
        })
    }

    pub fn agent_space_input_blocked(&self, space: SpaceId) -> bool {
        self.state
            .agent_spaces
            .view
            .as_ref()
            .is_some_and(|view| {
                view.space == space && view.mode == AgentViewMode::Takeover && view.exclusive
            })
            && self.state.resolve_agent_view_layout(None, false).is_some()
    }

    pub fn agent_space_meta(&self, space: SpaceId) -> Option<AgentSpaceMeta> {
        let info = self.space(space)?;
        let runtime = self.state.agent_spaces.runtimes.get(&space)?;
        let active_view = self
            .state
            .agent_spaces
            .view
            .as_ref()
            .filter(|view| view.space == space);
        let takeover_visible = self.state.resolve_agent_view_layout(None, false).is_some();
        Some(AgentSpaceMeta {
            id: space,
            name: info.name,
            socket: runtime.socket_path.clone(),
            width: runtime.configuration.size.w,
            height: runtime.configuration.size.h,
            scale: runtime.configuration.scale,
            refresh_millihertz: runtime.configuration.refresh_millihertz,
            window_count: info.window_count,
            lifetime: runtime.lifetime,
            idle_timeout_secs: runtime.idle_timeout_secs,
            view_mode: active_view.map_or(AgentViewMode::Detached, |view| view.mode),
            exclusive: active_view.is_some_and(|view| view.exclusive && takeover_visible),
        })
    }

    pub fn agent_spaces_meta(&self) -> Vec<AgentSpaceMeta> {
        let mut spaces: Vec<_> = self
            .state
            .agent_spaces
            .runtimes
            .keys()
            .filter_map(|space| self.agent_space_meta(*space))
            .collect();
        spaces.sort_by_key(|meta| meta.id.raw());
        spaces
    }

    pub fn retire_expired_agent_spaces(
        &mut self,
        now: Instant,
        connection_live: impl Fn(u64) -> bool,
    ) -> Vec<SpaceId> {
        if let Some(view) = &mut self.state.agent_spaces.view
            && let Some(conn) = view.host_connection
            && !connection_live(conn)
        {
            // Fall back to the compositor's built-in non-fullscreen chrome when the
            // external shell control connection disappears so users are never stranded.
            view.viewport = None;
            view.host_window = None;
            view.host_connection = None;
            view.chrome = true;
            self.state.agent_spaces.hovered_button = None;
            self.state.agent_spaces.view_revision.increment();
            self.state.refresh_pointer(InputTime::now());
            self.state.output_update = true;
        }
        let viewed = self
            .state
            .agent_spaces
            .view
            .as_ref()
            .map(|view| view.space);
        let expired: Vec<SpaceId> = self
            .state
            .agent_spaces
            .runtimes
            .iter()
            .filter_map(|(&space, runtime)| {
                let owner_dead = match runtime.lifetime {
                    AgentSpaceLifetime::Manual => false,
                    AgentSpaceLifetime::OwnerConnection(conn) => !connection_live(conn),
                };
                if owner_dead {
                    return Some(space);
                }
                let timeout = runtime.idle_timeout_secs?;
                if viewed == Some(space) {
                    return None;
                }
                let has_windows = self
                    .state
                    .windows
                    .values()
                    .any(|window| window.mapped && window.space == space);
                if has_windows {
                    return None;
                }
                (now.saturating_duration_since(runtime.last_activity)
                    >= Duration::from_secs(timeout))
                .then_some(space)
            })
            .collect();
        let mut destroyed = Vec::new();
        for space in expired {
            if self.destroy_agent_space(space) {
                destroyed.push(space);
            }
        }
        destroyed
    }

    pub fn destroy_agent_space(&mut self, space: SpaceId) -> bool {
        if !self.state.spaces.is_agent(space) {
            return false;
        }
        if self
            .state
            .agent_spaces
            .view
            .as_ref()
            .is_some_and(|view| view.space == space)
        {
            self.state.release_agent_takeover_buttons(InputTime::now());
            self.state.agent_spaces.clear_view();
            self.state.output_update = true;
        }
        let Some(mut runtime) = self.state.agent_spaces.runtimes.remove(&space) else {
            return false;
        };
        runtime.popup_grab = None;
        let popup_owners: Vec<_> = self
            .state
            .windows
            .values()
            .filter(|window| window.space == space)
            .map(|window| window.surface().id())
            .collect();
        for owner in popup_owners {
            self.state.dismiss_root_popups(&owner);
        }
        if self.active_space() == space
            && let Some(interactive) = self.state.spaces.first_interactive()
        {
            self.switch_space(interactive);
        }
        if let Some(token) = runtime.socket_token.take() {
            self.state.agent_spaces.listener_count =
                self.state.agent_spaces.listener_count.saturating_sub(1);
            if let Some(loop_) = &self.state.agent_spaces.loop_ {
                loop_.handle().remove(token);
            }
        }
        if let Some(path) = runtime.socket_path.take() {
            let _ = fs::remove_file(path);
        }
        if let Some(global) = runtime.output_global.take() {
            self.retire_global(global.global());
            global.disable::<State>(&self.display.handle());
        }
        if let Some(global) = runtime.seat.global() {
            self.retire_global(global);
        }

        let display = self.state.data_device.display.clone();
        set_data_device_focus::<State>(&display, &runtime.seat, None);
        set_primary_focus::<State>(&display, &runtime.seat, None);
        let text_input = runtime.seat.text_input();
        text_input.leave();
        text_input.set_focus(None);
        runtime
            .keyboard
            .set_focus(&mut self.state, None, SERIAL_COUNTER.next_serial());
        runtime.pointer.motion(
            &mut self.state,
            None,
            &MotionEvent {
                location: (0.0, 0.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::now(),
            },
        );
        runtime.pointer.frame(&mut self.state);

        // Move any desktop-owned windows placed into this agent space back to active interactive space,
        // and disconnect clients directly bound to this agent space.
        let fallback_space = self.active_space();
        let desktop_roots: Vec<_> = self
            .state
            .windows
            .values()
            .filter(|window| window.space == space && window.parent.is_none())
            .filter(|window| {
                window
                    .surface()
                    .client()
                    .and_then(|c| ClientState::space(&c))
                    != Some(space)
            })
            .map(|window| window.id.clone())
            .collect();
        for root in desktop_roots {
            self.move_window_to_space(&root, fallback_space);
        }

        let clients = std::mem::take(&mut runtime.clients);
        drop(runtime);
        let backend = self.display.handle().backend_handle();
        for client_id in clients {
            backend.kill_client(client_id, DisconnectReason::ConnectionClosed);
        }
        let _ = self.retire_disconnected_clients();
        let has_windows = self
            .state
            .windows
            .values()
            .any(|window| window.mapped && window.space == space);
        self.state.spaces.remove_empty(space, has_windows);
        true
    }

    pub fn agent_space_window_under(
        &self,
        space: SpaceId,
        point: Point<f64, Logical>,
    ) -> Option<WindowHit> {
        let hit = self.state.agent_surface_under(space, point)?;
        let position = hit.transform().local(point);
        Some(WindowHit {
            window: hit.window?,
            surface: hit.surface.id(),
            position,
        })
    }

    pub fn agent_space_pointer_location(&self, space: SpaceId) -> Option<Point<f64, Logical>> {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)
            .map(|runtime| runtime.pointer.current_location())
    }

    pub fn agent_space_popup_grab_active(&self, space: SpaceId) -> bool {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)
            .is_some_and(|runtime| runtime.popup_grab.is_some())
    }

    pub fn agent_space_popups(&self, space: SpaceId) -> Vec<(WindowId, Rectangle<i32, Logical>, bool)> {
        if !self.state.agent_spaces.contains(space) {
            return Vec::new();
        }
        let mut popups = Vec::new();
        for id in self.state.stacking.iter().rev() {
            let Some(window) = self
                .state
                .window(id)
                .filter(|w| w.mapped && !w.is_minimized() && w.space == space)
            else {
                continue;
            };
            for (popup, _) in self.state.scene_popups(&window.id.surface) {
                let Some(loc) = self.state.popup_location(popup.id()) else {
                    continue;
                };
                let Some(geom) = popup.geometry().filter(|g| !g.size.is_empty()) else {
                    continue;
                };
                popups.push((
                    window.id.clone(),
                    Rectangle::new(loc.to_i32_round(), geom.size),
                    popup.is_mapped(),
                ));
            }
        }
        popups
    }

    pub fn agent_space_keyboard_focus(&self, space: SpaceId) -> Option<&WindowId> {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)?
            .focused_window
            .as_ref()
            .filter(|id| {
                self.state
                    .window(id)
                    .is_some_and(|w| w.mapped && w.space == space)
            })
    }

    pub fn agent_space_focus_window(&mut self, space: SpaceId, target: Option<&WindowId>) -> bool {
        self.state.set_agent_space_focus(space, target, true)
    }

    pub fn agent_space_pointer_motion(
        &mut self,
        space: SpaceId,
        point: Point<f64, Logical>,
        time: InputTime,
    ) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let clamped = runtime.configuration.clamp_input(point);
        let pointer = runtime.pointer.clone();
        if runtime.interaction.is_some() {
            self.state.agent_interaction_motion(space, clamped);
            pointer.motion(
                &mut self.state,
                None,
                &MotionEvent {
                    location: clamped,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(&mut self.state);
            self.state.agent_spaces.note_input(space);
            return true;
        }
        if let Some(press) = runtime.titlebar_press.clone() {
            pointer.motion(
                &mut self.state,
                None,
                &MotionEvent {
                    location: clamped,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(&mut self.state);
            match press {
                AgentTitlebarPress::Button { window, kind, .. } => {
                    let inside = self
                        .state
                        .windows
                        .get(&window.surface)
                        .filter(|w| w.id == window && w.space == space)
                        .and_then(|w| {
                            let rect = w.titlebar_logical_rect()?;
                            titlebar_hit_test(
                                rect,
                                &self.state.titlebar_style,
                                w.mode() == WindowMode::Maximized,
                                clamped,
                            )
                        })
                        == Some(TitlebarPart::Button(kind));
                    if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                        if let Some(AgentTitlebarPress::Button { inside: slot, .. }) =
                            &mut runtime.titlebar_press
                            && *slot != inside
                        {
                            *slot = inside;
                            self.state.output_update = true;
                        }
                        let next_hover = inside.then_some((window, TitlebarPart::Button(kind)));
                        if runtime.hovered_titlebar != next_hover {
                            runtime.hovered_titlebar = next_hover;
                            self.state.output_update = true;
                        }
                    }
                }
                AgentTitlebarPress::DragPending {
                    window,
                    button,
                    start,
                } => {
                    let delta = clamped - start;
                    if delta.x.abs().max(delta.y.abs()) >= TITLEBAR_DRAG_THRESHOLD {
                        if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                            runtime.titlebar_press = None;
                        }
                        if self.state.start_agent_window_interaction(
                            space,
                            &window,
                            button,
                            start,
                            None,
                        ) {
                            self.state.agent_interaction_motion(space, clamped);
                        }
                    }
                }
                AgentTitlebarPress::Suppressed { .. } => {}
            }
            self.state.agent_spaces.note_input(space);
            return true;
        }
        let grab_owner = runtime
            .popup_grab
            .as_ref()
            .map(|grab| grab.owner().surface().clone());
        let hit = self.state.agent_scene_hit(space, clamped);
        let focus = if grab_owner.is_none()
            && let Some(SceneHit::Titlebar { window, part }) = hit
        {
            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                let next_hover = Some((window, part));
                if runtime.hovered_titlebar != next_hover {
                    runtime.hovered_titlebar = next_hover;
                    self.state.output_update = true;
                }
            }
            None
        } else {
            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space)
                && runtime.hovered_titlebar.take().is_some()
            {
                self.state.output_update = true;
            }
            match hit {
                Some(SceneHit::Surface(surface_hit)) => grab_owner
                    .as_ref()
                    .is_none_or(|owner| surface_hit.surface.id().same_client_as(owner))
                    .then_some((surface_hit.surface, surface_hit.origin)),
                Some(SceneHit::Tab(_) | SceneHit::Titlebar { .. }) | None => None,
            }
        };
        pointer.motion(
            &mut self.state,
            focus,
            &MotionEvent {
                location: clamped,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.state);
        self.state.agent_spaces.note_input(space);
        true
    }

    pub fn agent_space_pointer_button(
        &mut self,
        space: SpaceId,
        button: u32,
        state: ButtonState,
        time: InputTime,
    ) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let pointer = runtime.pointer.clone();
        let loc = pointer.current_location();
        let grab_owner = runtime
            .popup_grab
            .as_ref()
            .map(|grab| grab.owner().surface().clone());
        if state == ButtonState::Released {
            if runtime
                .interaction
                .as_ref()
                .is_some_and(|interaction| interaction.button == button)
            {
                self.state.finish_agent_interaction(space);
                if pointer.is_button_pressed(button) {
                    pointer.button(
                        &mut self.state,
                        &ButtonEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                            button,
                            state: ButtonState::Released,
                        },
                    );
                    pointer.frame(&mut self.state);
                }
                let _ = self.agent_space_pointer_motion(space, loc, time);
                return true;
            }
            if runtime
                .titlebar_press
                .as_ref()
                .is_some_and(|press| press.button() == button)
            {
                let press = self
                    .state
                    .agent_spaces
                    .runtimes
                    .get_mut(&space)
                    .and_then(|runtime| runtime.titlebar_press.take());
                if let Some(AgentTitlebarPress::Button {
                    window,
                    kind,
                    inside: true,
                    ..
                }) = press
                {
                    match kind {
                        TitlebarButtonKind::Close => {
                            self.state.close_window(&window);
                        }
                        TitlebarButtonKind::Maximize => {
                            let _ = self.change_window_mode(&window, WindowModeAction::ToggleMaximize);
                        }
                        TitlebarButtonKind::Minimize => {
                            let _ = self.set_window_minimized(&window, true);
                        }
                    }
                }
                let _ = self.agent_space_pointer_motion(space, loc, time);
                self.state.output_update = true;
                return true;
            }
        }
        if state == ButtonState::Pressed {
            if let Some(grab_owner) = grab_owner {
                let inside = self
                    .state
                    .agent_surface_under(space, loc)
                    .is_some_and(|hit| hit.surface.id().same_client_as(&grab_owner));
                if !inside {
                    self.state.dismiss_agent_popup_grab(space);
                    let _ = self.agent_space_pointer_motion(space, loc, time);
                    return true;
                }
            } else {
                match self.state.agent_scene_hit(space, loc) {
                    Some(SceneHit::Titlebar { window, part }) => {
                        self.agent_space_focus_window(space, Some(&window));
                        pointer.motion(
                            &mut self.state,
                            None,
                            &MotionEvent {
                                location: loc,
                                serial: SERIAL_COUNTER.next_serial(),
                                time,
                            },
                        );
                        pointer.frame(&mut self.state);
                        if button == 0x112 && part == TitlebarPart::Blank {
                            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space)
                            {
                                runtime.last_titlebar_click = None;
                                runtime.titlebar_press =
                                    Some(AgentTitlebarPress::Suppressed { button });
                            }
                            let _ = self.set_window_minimized(&window, true);
                            self.state.agent_spaces.note_input(space);
                            self.state.output_update = true;
                            return true;
                        }
                        if button != 0x110 {
                            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space)
                            {
                                runtime.titlebar_press =
                                    Some(AgentTitlebarPress::Suppressed { button });
                            }
                            self.state.agent_spaces.note_input(space);
                            return true;
                        }
                        match part {
                            TitlebarPart::Resize(edge) => {
                                if let Some(runtime) =
                                    self.state.agent_spaces.runtimes.get_mut(&space)
                                {
                                    runtime.last_titlebar_click = None;
                                }
                                if !self.state.start_agent_window_interaction(
                                    space,
                                    &window,
                                    button,
                                    loc,
                                    Some(edge),
                                ) && let Some(runtime) =
                                    self.state.agent_spaces.runtimes.get_mut(&space)
                                {
                                    runtime.titlebar_press =
                                        Some(AgentTitlebarPress::Suppressed { button });
                                }
                            }
                            TitlebarPart::Button(kind) => {
                                if let Some(runtime) =
                                    self.state.agent_spaces.runtimes.get_mut(&space)
                                {
                                    runtime.last_titlebar_click = None;
                                    runtime.titlebar_press = Some(AgentTitlebarPress::Button {
                                        window: window.clone(),
                                        button,
                                        kind,
                                        inside: true,
                                    });
                                    runtime.hovered_titlebar =
                                        Some((window, TitlebarPart::Button(kind)));
                                }
                            }
                            TitlebarPart::Blank => {
                                let is_double = self
                                    .state
                                    .agent_spaces
                                    .runtimes
                                    .get(&space)
                                    .and_then(|runtime| runtime.last_titlebar_click.as_ref())
                                    .is_some_and(|(prev_win, prev_time, prev_pos)| {
                                        *prev_win == window
                                            && time.micros().saturating_sub(prev_time.micros())
                                                <= TITLEBAR_DOUBLE_CLICK_MICROS
                                            && (*prev_pos - loc).x.abs().max((*prev_pos - loc).y.abs())
                                                <= TITLEBAR_DOUBLE_CLICK_DIST
                                    });
                                if is_double {
                                    if let Some(runtime) =
                                        self.state.agent_spaces.runtimes.get_mut(&space)
                                    {
                                        runtime.last_titlebar_click = None;
                                        runtime.titlebar_press =
                                            Some(AgentTitlebarPress::Suppressed { button });
                                    }
                                    let _ = self.change_window_mode(
                                        &window,
                                        WindowModeAction::ToggleMaximize,
                                    );
                                } else if let Some(runtime) =
                                    self.state.agent_spaces.runtimes.get_mut(&space)
                                {
                                    runtime.last_titlebar_click = Some((window.clone(), time, loc));
                                    runtime.titlebar_press =
                                        Some(AgentTitlebarPress::DragPending {
                                            window,
                                            button,
                                            start: loc,
                                        });
                                }
                            }
                        }
                        self.state.agent_spaces.note_input(space);
                        self.state.output_update = true;
                        return true;
                    }
                    Some(SceneHit::Surface(surface_hit)) => {
                        if let Some(window) = surface_hit.window {
                            self.agent_space_focus_window(space, Some(&window));
                        }
                    }
                    Some(SceneHit::Tab(_)) | None => {}
                }
            }
        }
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(surface) = pointer.current_focus()
            && let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space)
        {
            runtime.input_serials.record(
                2 + usize::from(state == ButtonState::Released),
                serial,
                surface.id(),
            );
        }
        pointer.button(
            &mut self.state,
            &ButtonEvent {
                serial,
                time,
                button,
                state,
            },
        );
        pointer.frame(&mut self.state);
        self.state.agent_spaces.note_input(space);
        if self
            .state
            .agent_spaces
            .view
            .as_ref()
            .is_some_and(|view| view.space == space)
        {
            self.state.output_update = true;
        }
        true
    }

    pub fn agent_space_pointer_drag(
        &mut self,
        space: SpaceId,
        from: Point<f64, Logical>,
        to: Point<f64, Logical>,
        button: u32,
        steps: u32,
        time: InputTime,
    ) -> bool {
        if self.session_locked()
            || steps == 0
            || !from.x.is_finite()
            || !from.y.is_finite()
            || !to.x.is_finite()
            || !to.y.is_finite()
            || !self.state.agent_spaces.contains(space)
        {
            return false;
        }
        if !self.agent_space_pointer_motion(space, from, time)
            || !self.agent_space_pointer_button(space, button, ButtonState::Pressed, time)
        {
            return false;
        }
        for step in 1..=steps {
            let progress = f64::from(step) / f64::from(steps);
            let point = (
                from.x + (to.x - from.x) * progress,
                from.y + (to.y - from.y) * progress,
            )
                .into();
            let step_time =
                InputTime::from_micros(time.micros().saturating_add(u64::from(step) * 8_000));
            let _ = self.agent_space_pointer_motion(space, point, step_time);
        }
        let end_time =
            InputTime::from_micros(time.micros().saturating_add((u64::from(steps) + 1) * 8_000));
        self.agent_space_pointer_button(space, button, ButtonState::Released, end_time)
    }

    pub fn agent_space_pointer_axis(
        &mut self,
        space: SpaceId,
        frame: smithay::input::pointer::AxisFrame,
    ) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let pointer = runtime.pointer.clone();
        pointer.axis(&mut self.state, frame);
        pointer.frame(&mut self.state);
        self.state.agent_spaces.note_input(space);
        if self
            .state
            .agent_spaces
            .view
            .as_ref()
            .is_some_and(|view| view.space == space)
        {
            self.state.output_update = true;
        }
        true
    }

    pub fn agent_space_keyboard_key(
        &mut self,
        space: SpaceId,
        key: Keycode,
        state: KeyState,
        time: InputTime,
    ) -> bool {
        if self.session_locked() {
            return false;
        }
        if !self.state.agent_spaces.contains(space) {
            return false;
        }
        self.state
            .forward_key_to_agent_space(space, key, state, SERIAL_COUNTER.next_serial(), time)
    }

    pub fn agent_space_set_clipboard(
        &mut self,
        space: SpaceId,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<usize, OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) else {
            return Err(OperationError::StaleTarget);
        };
        let mime_types = if mime == "text/plain;charset=utf-8" {
            vec![
                "text/plain;charset=utf-8".to_owned(),
                "text/plain".to_owned(),
            ]
        } else {
            vec![mime.to_owned()]
        };
        let seat = runtime.seat.clone();
        let len = bytes.len();
        runtime.clipboard_mimes = mime_types.clone();
        set_data_device_selection::<State>(
            &self.state.data_device.display,
            &seat,
            mime_types.clone(),
            SelectionPayload::AgentClipboard {
                mime_types,
                bytes: Arc::from(bytes),
            },
        );
        self.state.agent_spaces.touch(space);
        let _ = self.flush();
        Ok(len)
    }

    pub fn agent_space_read_clipboard(
        &mut self,
        space: SpaceId,
        requested_mime: Option<&str>,
    ) -> Result<AgentClipboardRead, OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return Err(OperationError::StaleTarget);
        };
        let seat = runtime.seat.clone();
        let available_mimes = runtime.clipboard_mimes.clone();
        let target_mime = match requested_mime {
            Some(req) => {
                if available_mimes.iter().any(|mime| mime == req) {
                    Some(req.to_owned())
                } else {
                    None
                }
            }
            None => ["text/plain;charset=utf-8", "text/plain"]
                .into_iter()
                .find(|candidate| available_mimes.iter().any(|mime| mime == candidate))
                .map(str::to_owned),
        };
        self.state.agent_spaces.touch(space);
        let Some(mime) = target_mime else {
            return Ok(AgentClipboardRead::Empty { available_mimes });
        };
        if let Some(payload) = current_data_device_selection_userdata::<State>(&seat) {
            if let SelectionPayload::AgentClipboard { bytes, .. } = &*payload {
                return Ok(AgentClipboardRead::Immediate {
                    mime,
                    bytes: bytes.to_vec(),
                    available_mimes,
                });
            }
            return Ok(AgentClipboardRead::Empty { available_mimes });
        }
        let (read_fd, write_fd) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK)
                .map_err(|_| OperationError::Failed)?;
        match request_data_device_client_selection::<State>(&seat, mime.clone(), write_fd) {
            Ok(()) => {
                let _ = self.flush();
                Ok(AgentClipboardRead::Pending {
                    mime,
                    read_fd,
                    available_mimes,
                })
            }
            Err(SelectionRequestError::NoSelection | SelectionRequestError::InvalidMimetype) => {
                Ok(AgentClipboardRead::Empty { available_mimes })
            }
            Err(_) => Err(OperationError::Failed),
        }
    }

    pub fn capture_agent_space_png(
        &mut self,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
        clip: &AgentScreenshotClip,
    ) -> Result<AgentScreenshot, io::Error> {
        let mut renderer = PixmanRenderer::new().map_err(io::Error::other)?;
        self.capture_agent_space_png_with_renderer(&mut renderer, space, path, advance_frame, clip)
    }

    pub fn capture_agent_space_png_gles(
        &mut self,
        renderer: &mut GlesRenderer,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
        clip: &AgentScreenshotClip,
    ) -> Result<AgentScreenshot, io::Error> {
        self.prepare_dmabuf_imports(renderer)
            .map_err(io::Error::other)?;
        self.capture_agent_space_png_with_renderer::<GlesRenderer, GlesTexture>(
            renderer,
            space,
            path,
            advance_frame,
            clip,
        )
    }

    fn capture_agent_space_png_with_renderer<R, T>(
        &mut self,
        renderer: &mut R,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
        clip: &AgentScreenshotClip,
    ) -> Result<AgentScreenshot, io::Error>
    where
        R: AppearanceRenderer + Offscreen<T> + ExportMem + Bind<T>,
        R::TextureId: Send + Clone + 'static,
        R::Error: std::error::Error + Send + Sync + 'static,
        smithay::backend::renderer::damage::Error<R::Error>: std::error::Error + Send + Sync + 'static,
    {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Screenshot path must be absolute",
            ));
        }
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Screenshot path requires parent")
        })?;
        let Some(config) = self.state.agent_spaces.configuration(space) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Target space is not an active agent space",
            ));
        };
        if let AgentScreenshotClip::Window(window_id) = clip
            && !self
                .window(window_id)
                .is_some_and(|w| w.mapped && w.space == space)
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Target window is not mapped in the agent space",
            ));
        }
        let region_copy_rect = match clip {
            AgentScreenshotClip::Full | AgentScreenshotClip::Window(_) => None,
            AgentScreenshotClip::Region(rect) => {
                if rect.size.w <= 0 || rect.size.h <= 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Screenshot region must have positive size",
                    ));
                }
                let output_bounds = Rectangle::from_size(config.bounds().size.to_i32_round());
                let Some(clipped) = output_bounds.intersection(*rect) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Screenshot region does not intersect the agent space output",
                    ));
                };
                if clipped.size.w <= 0 || clipped.size.h <= 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Screenshot region does not intersect the agent space output",
                    ));
                }
                let x0 = (f64::from(clipped.loc.x) * config.scale)
                    .floor()
                    .clamp(0.0, f64::from(config.size.w - 1)) as i32;
                let y0 = (f64::from(clipped.loc.y) * config.scale)
                    .floor()
                    .clamp(0.0, f64::from(config.size.h - 1)) as i32;
                let x1 = (f64::from(clipped.loc.x + clipped.size.w) * config.scale)
                    .ceil()
                    .clamp(f64::from(x0 + 1), f64::from(config.size.w)) as i32;
                let y1 = (f64::from(clipped.loc.y + clipped.size.h) * config.scale)
                    .ceil()
                    .clamp(f64::from(y0 + 1), f64::from(config.size.h)) as i32;
                Some(Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
            }
        };
        if advance_frame {
            self.send_agent_space_frame_callbacks(
                space,
                Duration::from_micros(InputTime::now().micros()),
            );
            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                runtime.last_frame_callback = Some(Instant::now());
            }
            let _ = self.flush();
        }
        if let AgentScreenshotClip::Window(window_id) = clip {
            let captured = self.capture_screenshot_with_renderer(
                renderer,
                &super::ScreenshotTarget::Window(window_id.clone()),
            )?;
            write_png_file(parent, path, &captured.png)?;
            self.state.agent_spaces.touch(space);
            return Ok(AgentScreenshot {
                width: captured.width as i32,
                height: captured.height as i32,
                bytes: captured.png.len(),
            });
        }
        let buffer_size = (config.size.w, config.size.h).into();
        let copy_rect = region_copy_rect.unwrap_or_else(|| Rectangle::from_size(buffer_size));
        let mut image = renderer
            .create_buffer(Fourcc::Argb8888, buffer_size)
            .map_err(io::Error::other)?;
        let mut compositor = OutputCompositor::new(OutputGeometry {
            size: config.size,
            scale: config.scale.into(),
            transform: Transform::Normal,
        });
        let elements = self
            .render_agent_space_elements(renderer, space)
            .map_err(io::Error::other)?;
        let rgba = {
            let mut target = renderer.bind(&mut image).map_err(io::Error::other)?;
            let rendered = compositor
                .render(
                    renderer,
                    &mut target,
                    0,
                    &elements,
                    Color32F::new(0.0, 0.0, 0.0, 1.0),
                )
                .map_err(io::Error::other)?;
            rendered.sync.wait().map_err(io::Error::other)?;
            let mapping = renderer
                .copy_framebuffer(&target, copy_rect, Fourcc::Argb8888)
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
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(
                &mut encoded,
                copy_rect.size.w as u32,
                copy_rect.size.h as u32,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(io::Error::other)?;
            writer.write_image_data(&rgba).map_err(io::Error::other)?;
        }
        write_png_file(parent, path, &encoded)?;
        self.state.agent_spaces.touch(space);
        Ok(AgentScreenshot {
            width: copy_rect.size.w,
            height: copy_rect.size.h,
            bytes: encoded.len(),
        })
    }

    pub(super) fn agent_view_elements<R>(
        &self,
        renderer: &mut R,
        target: Option<OutputConfiguration>,
        output: Option<&WeakOutput>,
        geometry: OverlayGeometry,
        programs: Option<&R::Programs>,
        blur_programs: Option<&R::BlurPrograms>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        let Some(programs) = programs else {
            return Ok(Vec::new());
        };
        let Some(layout) = self.state.resolve_agent_view_layout(target, true) else {
            return Ok(Vec::new());
        };
        if let Some(target_out) = output
            && layout.output_identity.as_ref() != Some(target_out)
        {
            return Ok(Vec::new());
        }
        let view = &layout.view;
        let overlay = Overlay {
            programs,
            blur: blur_programs,
            output: geometry.output,
            revision: self.state.agent_spaces.view_revision,
            target: geometry.target,
        };
        let mut elements = Vec::new();
        let frame_radius = u32::try_from(layout.radius.max(0)).unwrap_or(0);
        let frame_shape = geometry.shape(layout.frame_rect, frame_radius);

        if view.chrome {
            let accent = if view.mode == AgentViewMode::Takeover {
                [0.92, 0.62, 0.14, 0.95]
            } else {
                [0.16, 0.75, 0.70, 0.92]
            };
            elements.push(overlay.stroke(
                &self.state.agent_spaces.preview_border_id,
                frame_shape,
                2.0,
                overlay_color(accent, 1.0),
            ));
        }

        if let Some(hdr) = layout.header_rect {
            let phys_loc = |loc: Point<f64, Logical>| {
                (loc - geometry.origin.to_f64()).to_physical(geometry.scale)
            };
            let space_name = self
                .space(view.space)
                .map_or_else(|| "Agent".to_owned(), |info| info.name);
            let mut text_right = hdr.loc.x + hdr.size.w - 8.0;

            if let Some(close_btn) = layout.close_button {
                text_right = close_btn.loc.x - 6.0;
                let hovered =
                    self.state.agent_spaces.hovered_button == Some(AgentChromeButton::Close);
                let fill = if hovered {
                    [0.78, 0.24, 0.28, 0.96]
                } else {
                    CARD
                };
                if close_btn.size.w >= 12.0 && close_btn.size.h >= 10.0 {
                    let font_px = ((close_btn.size.h * 0.68) as f32).clamp(9.0, 15.0);
                    let mut cache = self.state.agent_spaces.close_label.borrow_mut();
                    if let Some(label) = cache.render(
                        "×",
                        close_btn.size.w.round() as i32,
                        close_btn.size.h.round() as i32,
                        font_px,
                        geometry.scale,
                        [244, 246, 252, 255],
                    ) {
                        let lsz = label.logical_size();
                        let pos = Point::from((
                            close_btn.loc.x + (close_btn.size.w - f64::from(lsz.w)) * 0.5,
                            close_btn.loc.y + (close_btn.size.h - f64::from(lsz.h)) * 0.5,
                        ));
                        elements.push(label.element(renderer, phys_loc(pos), 1.0)?);
                    }
                }
                elements.push(overlay.fill(
                    &self.state.agent_spaces.view_close_btn_id,
                    geometry.shape(close_btn, 5),
                    overlay_color(fill, 1.0),
                ));
            }

            if let Some(mode_btn) = layout.mode_button {
                text_right = mode_btn.loc.x - 6.0;
                let hovered =
                    self.state.agent_spaces.hovered_button == Some(AgentChromeButton::ModeToggle);
                let fill = if hovered { CARD_HOVER } else { CARD };
                let label_text = match view.mode {
                    AgentViewMode::Preview | AgentViewMode::Observe => "Takeover",
                    AgentViewMode::Takeover => "Observe",
                    AgentViewMode::Detached => "",
                };
                if !label_text.is_empty() && mode_btn.size.w >= 24.0 && mode_btn.size.h >= 10.0 {
                    let font_px = ((mode_btn.size.h * 0.52) as f32).clamp(8.5, 12.5);
                    let mut cache = self.state.agent_spaces.mode_label.borrow_mut();
                    if let Some(label) = cache.render(
                        label_text,
                        (mode_btn.size.w - 6.0).round() as i32,
                        mode_btn.size.h.round() as i32,
                        font_px,
                        geometry.scale,
                        [236, 240, 250, 255],
                    ) {
                        let lsz = label.logical_size();
                        let pos = Point::from((
                            mode_btn.loc.x + (mode_btn.size.w - f64::from(lsz.w)) * 0.5,
                            mode_btn.loc.y + (mode_btn.size.h - f64::from(lsz.h)) * 0.5,
                        ));
                        elements.push(label.element(renderer, phys_loc(pos), 1.0)?);
                    }
                }
                elements.push(overlay.fill(
                    &self.state.agent_spaces.view_mode_btn_id,
                    geometry.shape(mode_btn, 5),
                    overlay_color(fill, 1.0),
                ));
            }

            let title_text = match view.mode {
                AgentViewMode::Takeover => format!("TAKEOVER · {space_name} · Super+Shift+Esc"),
                AgentViewMode::Observe => format!("OBSERVE · {space_name} · Esc"),
                AgentViewMode::Preview => format!("PREVIEW · {space_name}"),
                AgentViewMode::Detached => String::new(),
            };
            let title_max_w = (text_right - (hdr.loc.x + 10.0)).round() as i32;
            if !title_text.is_empty() && title_max_w >= 16 && hdr.size.h >= 12.0 {
                let font_px = ((hdr.size.h * 0.42) as f32).clamp(8.5, 13.0);
                let mut cache = self.state.agent_spaces.header_label.borrow_mut();
                if let Some(label) = cache.render(
                    &title_text,
                    title_max_w,
                    hdr.size.h.round() as i32,
                    font_px,
                    geometry.scale,
                    [236, 240, 250, 255],
                ) {
                    let lsz = label.logical_size();
                    let pos = Point::from((
                        hdr.loc.x + 10.0,
                        hdr.loc.y + (hdr.size.h - f64::from(lsz.h)) * 0.5,
                    ));
                    elements.push(label.element(renderer, phys_loc(pos), 1.0)?);
                }
            }

            let divider = Rectangle::new(
                (hdr.loc.x, hdr.loc.y + hdr.size.h - 1.0).into(),
                (hdr.size.w, 1.0).into(),
            );
            elements.push(overlay.fill(
                &self.state.agent_spaces.view_header_id,
                geometry.shape(divider, 0),
                overlay_color(OUTLINE, 1.0),
            ));
        }

        let content_radius = if layout.header_rect.is_some() {
            0
        } else {
            frame_radius
        };
        let clip_shape = geometry.shape(layout.content_rect, content_radius);
        if view.mode != AgentViewMode::Takeover
            && let Some(runtime) = self
                .state
                .agent_spaces
                .runtimes
                .get(&view.space)
                .filter(|runtime| runtime.last_input_at.is_some())
            && layout.content_rect.size.w >= 48.0
            && layout.content_rect.size.h >= 48.0
        {
            let ptr = runtime.pointer.current_location();
            let center = layout.content_rect.loc + ptr.upscale(layout.fit);
            if layout.content_rect.contains(center) {
                let dot_rect = Rectangle::new((center.x - 2.0, center.y - 2.0).into(), (4.0, 4.0).into());
                let ring_rect =
                    Rectangle::new((center.x - 5.0, center.y - 5.0).into(), (10.0, 10.0).into());
                elements.push(overlay.fill(
                    &self.state.agent_spaces.view_cursor_dot_id,
                    geometry.shape(dot_rect, 2),
                    overlay_color([0.98, 0.99, 1.0, 0.96], 1.0),
                ));
                elements.push(overlay.fill(
                    &self.state.agent_spaces.view_cursor_ring_id,
                    geometry.shape(ring_rect, 5),
                    overlay_color([0.16, 0.75, 0.70, 0.92], 1.0),
                ));
            }
        }
        let focused_id = self.agent_space_keyboard_focus(view.space).cloned();
        let style = self.state.appearance;
        let focus_ring = !self.state.client_window_decorations
            && style.focus_width > 0
            && style.focus_color[3] > 0.0;
        let mut rendered_any_window = false;
        for id in self.state.stacking.iter().rev() {
            let Some(window) = self
                .state
                .window(id)
                .filter(|w| w.mapped && !w.is_minimized() && w.space == view.space)
            else {
                continue;
            };
            let Some(loc) = window.location() else {
                continue;
            };
            let Some(geom) = window.geometry().filter(|g| !g.size.is_empty()) else {
                continue;
            };
            if !self.state.window_blocked_for(window, geometry.target) {
                for (popup, _) in self.state.scene_popups(&window.id.surface) {
                    let Some(popup_loc) = self.state.popup_location(popup.id()) else {
                        continue;
                    };
                    let Some(popup_geom) = popup.geometry().filter(|g| !g.size.is_empty()) else {
                        continue;
                    };
                    let popup_dest_logical = Rectangle::new(
                        layout.content_rect.loc + popup_loc.upscale(layout.fit),
                        popup_geom.size.to_f64().upscale(layout.fit),
                    );
                    let popup_dest_phys = Rectangle::new(
                        (popup_dest_logical.loc - geometry.origin.to_f64())
                            .to_physical(geometry.scale)
                            .to_i32_round(),
                        popup_dest_logical
                            .size
                            .to_physical(geometry.scale)
                            .to_i32_round(),
                    );
                    if popup_dest_phys.is_empty() {
                        continue;
                    }
                    self.push_surface_preview(
                        renderer,
                        popup.native.wl_surface(),
                        popup_geom,
                        clip_shape,
                        popup_dest_phys,
                        geometry.scale,
                        1.0,
                        &overlay,
                        2,
                        &mut elements,
                    )?;
                }
            }
            let dest_logical = Rectangle::new(
                layout.content_rect.loc + loc.to_f64().upscale(layout.fit),
                geom.size.to_f64().upscale(layout.fit),
            );
            let dest_phys = Rectangle::new(
                (dest_logical.loc - geometry.origin.to_f64())
                    .to_physical(geometry.scale)
                    .to_i32_round(),
                dest_logical.size.to_physical(geometry.scale).to_i32_round(),
            );
            if dest_phys.is_empty() {
                continue;
            }
            self.push_window_preview(
                renderer,
                window,
                clip_shape,
                dest_phys,
                geometry.scale,
                1.0,
                &overlay,
                2,
                &mut elements,
            )?;
            rendered_any_window = true;
            if focus_ring
                && focused_id.as_ref() == Some(&window.id)
                && window.mode() != WindowMode::Fullscreen
                && !dest_logical.size.is_empty()
            {
                let radius =
                    (f64::from(style.corner_radius) * layout.fit).round().max(0.0) as u32;
                let ring_shape = geometry.shape(dest_logical, radius);
                let ring = Ring::overlay(
                    self.state.agent_spaces.view_focus_ring_id.clone(),
                    self.state.agent_spaces.view_revision,
                    ring_shape,
                    (f64::from(style.focus_width) * layout.fit).max(1.0),
                    style.focus_color,
                );
                if let Some(ring_el) = RingElement::new(
                    ring,
                    programs.clone(),
                    Some(clip_shape.rect),
                ) {
                    elements.push(SceneElement::Ring(ring_el));
                }
            }
            if window.mode.backdrop.is_some() {
                elements.push(overlay.fill(
                    &self.state.agent_spaces.view_fullscreen_bg_id,
                    clip_shape,
                    overlay_color([0.0, 0.0, 0.0, 1.0], 1.0),
                ));
                break;
            }
        }
        if !rendered_any_window
            && layout.content_rect.size.w >= 140.0
            && layout.content_rect.size.h >= 44.0
        {
            let phys_loc = |loc: Point<f64, Logical>| {
                (loc - geometry.origin.to_f64()).to_physical(geometry.scale)
            };
            let max_w = (layout.content_rect.size.w - 24.0).round() as i32;
            let mut cache = self.state.agent_spaces.empty_label.borrow_mut();
            if let Some(label) = cache.render(
                "No windows",
                max_w,
                28,
                12.0,
                geometry.scale,
                [176, 184, 204, 210],
            ) {
                let lsz = label.logical_size();
                let pos = Point::from((
                    layout.content_rect.loc.x + (layout.content_rect.size.w - f64::from(lsz.w)) * 0.5,
                    layout.content_rect.loc.y + (layout.content_rect.size.h - f64::from(lsz.h)) * 0.5,
                ));
                elements.push(label.element(renderer, phys_loc(pos), 1.0)?);
            }
        }

        if view.chrome || layout.host_window.is_none() {
            let bg_shape = if view.chrome { frame_shape } else { clip_shape };
            elements.push(overlay.fill(
                &self.state.agent_spaces.preview_bg_id,
                bg_shape,
                overlay_color(PANEL, 1.0),
            ));
        }

        if let Some(dim) = layout.dim_area {
            elements.push(overlay.fill(
                &self.state.agent_spaces.view_backdrop_id,
                geometry.shape(dim, 0),
                overlay_color([0.04, 0.05, 0.08, 0.42], 1.0),
            ));
        }

        Ok(elements)
    }

    pub fn render_agent_space_elements<R>(
        &self,
        renderer: &mut R,
        space: SpaceId,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return Ok(Vec::new());
        };
        let config = runtime.configuration;
        let output_id = runtime.output.downgrade();
        let focused = self.agent_space_keyboard_focus(space).cloned();
        let (programs, blur_programs) = self.scene_programs(renderer, false)?;
        self.render_windows_elements(
            renderer,
            Some(config),
            Some(&output_id),
            config.location,
            config.scale.into(),
            focused,
            super::RenderTarget::Display,
            programs,
            blur_programs,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            |visit| self.state.visit_windows_in_space(space, Some(&output_id), visit),
        )
    }

    pub fn agent_space_commit_generation(&self, space: SpaceId) -> Option<u64> {
        self.state
            .agent_spaces
            .runtimes
            .get(&space)
            .map(|runtime| runtime.commit_generation)
    }

    pub fn agent_space_needs_frame_settle(
        &self,
        space: SpaceId,
        now: Instant,
        advance_frame: bool,
    ) -> bool {
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let has_windows = self
            .state
            .windows
            .values()
            .any(|window| window.mapped && !window.is_minimized() && window.space == space);
        if !has_windows {
            return false;
        }
        advance_frame
            || self.agent_space_has_pending_frame_callbacks(space)
            || (runtime
                .last_input_at
                .is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_millis(250))
                && runtime.commit_generation == runtime.last_input_commit_generation)
    }

    pub fn pace_agent_space_frame_callbacks(&mut self, now: Instant) -> Option<Duration> {
        let spaces: Vec<_> = self.state.agent_spaces.runtimes.keys().copied().collect();
        let mut flushed = false;
        let mut next_delay: Option<Duration> = None;
        for space in spaces {
            if !self.agent_space_has_pending_frame_callbacks(space) {
                continue;
            }
            let Some((interval, last)) = self
                .state
                .agent_spaces
                .runtimes
                .get(&space)
                .map(|runtime| {
                    (
                        frame_interval_for_refresh(runtime.configuration.refresh_millihertz),
                        runtime.last_frame_callback,
                    )
                })
            else {
                continue;
            };
            let next_tick = last.map(|last| last + interval);
            if next_tick.is_none_or(|tick| now >= tick) {
                if self.send_agent_space_frame_callbacks(
                    space,
                    Duration::from_micros(InputTime::now().micros()),
                ) > 0
                {
                    flushed = true;
                }
                // Advance in fixed phase steps when waking within one period so
                // timer wake latency does not accumulate into steady FPS drift,
                // while snapping to `now` after idle/stalls to avoid bursts.
                let next_last = match next_tick {
                    Some(tick) if now < tick + interval => tick,
                    _ => now,
                };
                if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                    runtime.last_frame_callback = Some(next_last);
                }
            } else if let Some(tick) = next_tick {
                let remaining = tick.saturating_duration_since(now);
                next_delay = Some(next_delay.map_or(remaining, |cur| cur.min(remaining)));
            }
        }
        if flushed {
            let _ = self.flush();
        }
        next_delay
    }

    fn agent_space_surfaces(&self, space: SpaceId) -> Vec<WlSurface> {
        let mut surfaces = Vec::new();
        for window in self
            .state
            .windows
            .values()
            .filter(|window| window.mapped && !window.is_minimized() && window.space == space)
        {
            surfaces.push(window.surface().clone());
            for (popup, _) in self.state.scene_popups(&window.id.surface) {
                surfaces.push(popup.native.wl_surface().clone());
            }
        }
        surfaces
    }

    fn agent_space_has_pending_frame_callbacks(&self, space: SpaceId) -> bool {
        let pending = std::cell::Cell::new(false);
        for root in self.agent_space_surfaces(space) {
            with_surface_tree_downward(
                &root,
                (),
                |_, _, _| {
                    if pending.get() {
                        TraversalAction::SkipChildren
                    } else {
                        TraversalAction::DoChildren(())
                    }
                },
                |_, states, _| {
                    if !pending.get()
                        && !states
                            .cached_state
                            .get::<SurfaceAttributes>()
                            .current()
                            .frame_callbacks
                            .is_empty()
                    {
                        pending.set(true);
                    }
                },
                |_, _, _| !pending.get(),
            );
            if pending.get() {
                return true;
            }
        }
        false
    }

    pub fn send_agent_space_frame_callbacks(&mut self, space: SpaceId, time: Duration) -> usize {
        let mut sent = 0;
        let millis = time.as_millis() as u32;
        for root in self.agent_space_surfaces(space) {
            with_surface_tree_downward(
                &root,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |_, states, _| {
                    let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                    for callback in attributes.current().frame_callbacks.drain(..) {
                        callback.done(millis);
                        sent += 1;
                    }
                },
                |_, _, _| true,
            );
        }
        sent
    }

    pub fn agent_space_commit_text(
        &mut self,
        space: SpaceId,
        text: &str,
        time: InputTime,
    ) -> Result<bool, OperationError> {
        if text.is_empty() || text.len() > 4096 || text.contains('\0') {
            return Err(OperationError::Unsupported);
        }
        if self.session_locked() {
            return Ok(false);
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return Err(OperationError::StaleTarget);
        };
        let Some(_surface) = runtime.keyboard.current_focus().filter(|s| s.is_alive()) else {
            return Err(OperationError::BlockedTarget);
        };
        let seat = runtime.seat.clone();
        let text_input = seat.text_input();
        let mut committed = false;
        text_input.with_active_text_input(|ti, _| {
            ti.commit_string(Some(text.to_owned()));
            committed = true;
        });
        if committed {
            text_input.done(false);
            self.state.agent_spaces.note_input(space);
            if self
                .state
                .agent_spaces
                .view
                .as_ref()
                .is_some_and(|view| view.space == space)
            {
                self.state.output_update = true;
            }
            return Ok(true);
        }

        // Validate every character up front so unsupported non-ASCII text produces no partial input.
        let mut keystrokes = Vec::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let normalized = if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                '\n'
            } else {
                ch
            };
            let Some(pair) = ascii_to_evdev(normalized) else {
                return Err(OperationError::Unsupported);
            };
            keystrokes.push(pair);
        }
        const SHIFT_KEYCODE: u32 = 42 + 8;
        for (evdev, shift) in keystrokes {
            if shift {
                self.agent_space_keyboard_key(
                    space,
                    Keycode::new(SHIFT_KEYCODE),
                    KeyState::Pressed,
                    time,
                );
            }
            let code = Keycode::new(evdev + 8);
            self.agent_space_keyboard_key(space, code, KeyState::Pressed, time);
            self.agent_space_keyboard_key(space, code, KeyState::Released, time);
            if shift {
                self.agent_space_keyboard_key(
                    space,
                    Keycode::new(SHIFT_KEYCODE),
                    KeyState::Released,
                    time,
                );
            }
        }
        Ok(true)
    }

    pub fn agent_space_key_combo(
        &mut self,
        space: SpaceId,
        evdev_codes: &[u32],
        time: InputTime,
    ) -> bool {
        if evdev_codes.is_empty() || self.session_locked() {
            return false;
        }
        if !self.state.agent_spaces.contains(space) {
            return false;
        }
        let mut pressed = Vec::with_capacity(evdev_codes.len());
        for &evdev in evdev_codes {
            let Some(xkb) = evdev.checked_add(8) else {
                for &held in pressed.iter().rev() {
                    let _ =
                        self.agent_space_keyboard_key(space, Keycode::new(held), KeyState::Released, time);
                }
                return false;
            };
            if !self.agent_space_keyboard_key(space, Keycode::new(xkb), KeyState::Pressed, time) {
                for &held in pressed.iter().rev() {
                    let _ =
                        self.agent_space_keyboard_key(space, Keycode::new(held), KeyState::Released, time);
                }
                return false;
            }
            pressed.push(xkb);
        }
        let mut all_ok = true;
        for &xkb in pressed.iter().rev() {
            if !self.agent_space_keyboard_key(space, Keycode::new(xkb), KeyState::Released, time) {
                all_ok = false;
            }
        }
        all_ok
    }

    pub fn agent_space_pointer_scroll(
        &mut self,
        space: SpaceId,
        position: Option<Point<f64, Logical>>,
        dx: f64,
        dy: f64,
        source: AxisSource,
        time: InputTime,
    ) -> bool {
        if self.session_locked()
            || !dx.is_finite()
            || !dy.is_finite()
            || (dx == 0.0 && dy == 0.0)
        {
            return false;
        }
        if let Some(point) = position
            && !self.agent_space_pointer_motion(space, point, time)
        {
            return false;
        }
        let mut frame = AxisFrame::new(time).source(source);
        if dx != 0.0 {
            frame = frame.value(Axis::Horizontal, dx);
            if matches!(source, AxisSource::Wheel | AxisSource::WheelTilt) {
                frame = frame.v120(Axis::Horizontal, (dx * 8.0).round() as i32);
            }
        }
        if dy != 0.0 {
            frame = frame.value(Axis::Vertical, dy);
            if matches!(source, AxisSource::Wheel | AxisSource::WheelTilt) {
                frame = frame.v120(Axis::Vertical, (dy * 8.0).round() as i32);
            }
        }
        self.agent_space_pointer_axis(space, frame)
    }
}

fn write_png_file(parent: &Path, path: &Path, encoded: &[u8]) -> io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    io::Write::write_all(&mut temp, encoded)?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Maps printable US-QWERTY ASCII plus newline and tab to `(evdev_code, needs_shift)`.
pub(crate) fn ascii_to_evdev(ch: char) -> Option<(u32, bool)> {
    const LETTERS: [u32; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
        45, 21, 44,
    ];
    match ch {
        '\n' => Some((28, false)),
        '\t' => Some((15, false)),
        ' ' => Some((57, false)),
        'a'..='z' => Some((LETTERS[(ch as u8 - b'a') as usize], false)),
        'A'..='Z' => Some((LETTERS[(ch as u8 - b'A') as usize], true)),
        '1'..='9' => Some((u32::from(ch as u8 - b'1') + 2, false)),
        '0' => Some((11, false)),
        '!' => Some((2, true)),
        '@' => Some((3, true)),
        '#' => Some((4, true)),
        '$' => Some((5, true)),
        '%' => Some((6, true)),
        '^' => Some((7, true)),
        '&' => Some((8, true)),
        '*' => Some((9, true)),
        '(' => Some((10, true)),
        ')' => Some((11, true)),
        '-' => Some((12, false)),
        '_' => Some((12, true)),
        '=' => Some((13, false)),
        '+' => Some((13, true)),
        '[' => Some((26, false)),
        '{' => Some((26, true)),
        ']' => Some((27, false)),
        '}' => Some((27, true)),
        ';' => Some((39, false)),
        ':' => Some((39, true)),
        '\'' => Some((40, false)),
        '"' => Some((40, true)),
        '`' => Some((41, false)),
        '~' => Some((41, true)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        ',' => Some((51, false)),
        '<' => Some((51, true)),
        '.' => Some((52, false)),
        '>' => Some((52, true)),
        '/' => Some((53, false)),
        '?' => Some((53, true)),
        _ => None,
    }
}
