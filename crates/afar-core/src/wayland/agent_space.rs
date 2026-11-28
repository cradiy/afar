use std::{
    collections::HashMap,
    fs, io,
    os::{fd::AsFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{Axis, AxisSource, ButtonState, InputTime, KeyState},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen, TextureMapping, element::Id,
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
        wayland_server::{
            BindError, Client, DisplayHandle, ListeningSocket, Resource,
            backend::{ClientId, DisconnectReason},
        },
    },
    utils::{Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Size, Transform},
    wayland::{
        compositor::{SurfaceAttributes, TraversalAction, with_surface_tree_downward},
        output::OutputGlobal,
        selection::{data_device::set_data_device_focus, primary_selection::set_primary_focus},
        text_input::TextInputSeat,
    },
};

use crate::composition::{OutputCompositor, OutputGeometry};

use super::{
    ClientState, OperationError, OutputConfiguration, SpaceId, State, WaylandServer, WindowId,
    WlSurface,
    appearance::AppearanceRenderer,
    input_activity::InputSerials,
    overlay::{Overlay, OverlayGeometry, PANEL},
    scene::{SceneElement, SceneHit, WindowHit},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentView {
    pub space: SpaceId,
    pub mode: AgentViewMode,
    pub exclusive: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSpaceMeta {
    pub id: SpaceId,
    pub name: String,
    pub socket: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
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

pub(super) struct AgentRuntime {
    pub(super) space: SpaceId,
    pub(super) output: Output,
    output_global: Option<OutputGlobal>,
    pub(super) configuration: OutputConfiguration,
    pub(super) seat: Seat<State>,
    pub(super) pointer: PointerHandle<State>,
    pub(super) keyboard: KeyboardHandle<State>,
    pub(super) focused_window: Option<WindowId>,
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
}

pub(super) struct AgentSpaces {
    display: DisplayHandle,
    loop_: Option<EventLoop<'static, Vec<(UnixStream, SpaceId)>>>,
    listener_count: usize,
    pub(super) runtimes: HashMap<SpaceId, AgentRuntime>,
    pub(super) view: Option<AgentView>,
    pub(super) view_revision: CommitCounter,
    preview_bg_id: Id,
    preview_border_id: Id,
    view_backdrop_id: Id,
    view_banner_id: Id,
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
            preview_bg_id: Id::new(),
            preview_border_id: Id::new(),
            view_backdrop_id: Id::new(),
            view_banner_id: Id::new(),
        })
    }

    pub(super) fn touch(&mut self, space: SpaceId) {
        if let Some(runtime) = self.runtimes.get_mut(&space) {
            runtime.last_activity = Instant::now();
        }
        if self.view.is_some_and(|view| view.space == space) {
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
        if self.view.is_some_and(|view| view.space == space) {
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

    pub(super) fn retire_clients(&mut self, disconnected: &[ClientId]) {
        for runtime in self.runtimes.values_mut() {
            runtime.clients.retain(|id| !disconnected.contains(id));
        }
    }

    pub(super) fn retire_window(&mut self, space: SpaceId, id: &WindowId, surface: &WlSurface) {
        if let Some(runtime) = self.runtimes.get(&space) {
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surf, _, _| runtime.output.leave(surf),
                |_, _, _| true,
            );
        }
        self.clear_focus_if(space, id);
    }

    pub(super) fn create_runtime(
        &mut self,
        seats: &mut SeatState<State>,
        space: SpaceId,
        size: Size<i32, Physical>,
        scale: f64,
        repeat: (i32, i32),
    ) {
        assert!(size.w > 0 && size.h > 0);
        assert!(scale.is_finite() && scale > 0.0);
        let configuration = OutputConfiguration {
            size,
            refresh_millihertz: 60_000,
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
            refresh: 60_000,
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

    fn agent_surface_under(
        &self,
        space: SpaceId,
        point: Point<f64, Logical>,
    ) -> Option<super::scene::SurfaceHit> {
        let runtime = self.agent_spaces.runtimes.get(&space)?;
        let identity = runtime.output.downgrade();
        let hit = self.visit_windows_in_space(space, Some(&identity), |node| {
            self.hit_test_tree(node, point, None, false, &mut None)
        });
        match hit.break_value().flatten()? {
            SceneHit::Surface(hit) => Some(hit),
            SceneHit::Tab(_) | SceneHit::Titlebar { .. } => None,
        }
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

fn pip_container(
    output: Rectangle<f64, Logical>,
    agent_size: Size<f64, Logical>,
) -> Option<Rectangle<f64, Logical>> {
    if output.size.w < 48.0 || output.size.h < 48.0 || agent_size.w <= 0.0 || agent_size.h <= 0.0
    {
        return None;
    }
    let margin = (output.size.w * 0.04).clamp(4.0, 20.0);
    let max_w = (output.size.w * 0.28).clamp(32.0, 480.0).min(output.size.w - margin * 2.0);
    let max_h = (output.size.h * 0.35).clamp(24.0, 320.0).min(output.size.h - margin * 2.0);
    let fit = (max_w / agent_size.w).min(max_h / agent_size.h);
    if !fit.is_finite() || fit <= 0.0 {
        return None;
    }
    let size = agent_size.upscale(fit);
    let loc = Point::from((
        output.loc.x + output.size.w - size.w - margin,
        output.loc.y + output.size.h - size.h - margin,
    ));
    Some(Rectangle::new(loc, size))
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
        self.state.agent_spaces.view
    }

    pub fn set_agent_view(
        &mut self,
        space: Option<SpaceId>,
        mode: AgentViewMode,
        exclusive: bool,
    ) -> Result<Option<AgentView>, OperationError> {
        if self.session_locked() {
            return Err(OperationError::Locked);
        }
        let next = match mode {
            AgentViewMode::Detached => {
                if space.is_none()
                    || self
                        .state
                        .agent_spaces
                        .view
                        .is_some_and(|view| Some(view.space) == space)
                {
                    None
                } else {
                    self.state.agent_spaces.view
                }
            }
            AgentViewMode::Preview | AgentViewMode::Observe | AgentViewMode::Takeover => {
                let Some(space) = space.filter(|id| self.state.agent_spaces.contains(*id)) else {
                    return Err(OperationError::StaleTarget);
                };
                self.state.agent_spaces.touch(space);
                Some(AgentView {
                    space,
                    mode,
                    exclusive: mode == AgentViewMode::Takeover && exclusive,
                })
            }
        };
        if self.state.agent_spaces.view != next {
            let takeover_toggled = self
                .state
                .agent_spaces
                .view
                .is_some_and(|v| v.mode == AgentViewMode::Takeover)
                != next.is_some_and(|v| v.mode == AgentViewMode::Takeover);
            self.state.agent_spaces.view = next;
            self.state.agent_spaces.view_revision.increment();
            if takeover_toggled {
                self.state.refresh_pointer(InputTime::now());
            }
            self.state.output_update = true;
        }
        Ok(self.state.agent_spaces.view)
    }

    pub fn agent_space_input_blocked(&self, space: SpaceId) -> bool {
        self.state.agent_spaces.view
            == Some(AgentView {
                space,
                mode: AgentViewMode::Takeover,
                exclusive: true,
            })
    }

    pub fn agent_space_meta(&self, space: SpaceId) -> Option<AgentSpaceMeta> {
        let info = self.space(space)?;
        let runtime = self.state.agent_spaces.runtimes.get(&space)?;
        let active_view = self
            .state
            .agent_spaces
            .view
            .filter(|view| view.space == space);
        Some(AgentSpaceMeta {
            id: space,
            name: info.name,
            socket: runtime.socket_path.clone(),
            width: runtime.configuration.size.w,
            height: runtime.configuration.size.h,
            scale: runtime.configuration.scale,
            window_count: info.window_count,
            lifetime: runtime.lifetime,
            idle_timeout_secs: runtime.idle_timeout_secs,
            view_mode: active_view.map_or(AgentViewMode::Detached, |view| view.mode),
            exclusive: active_view.is_some_and(|view| view.exclusive),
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
        let viewed = self.state.agent_spaces.view.map(|view| view.space);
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
        let Some(mut runtime) = self.state.agent_spaces.runtimes.remove(&space) else {
            return false;
        };
        if self
            .state
            .agent_spaces
            .view
            .is_some_and(|view| view.space == space)
        {
            self.state.agent_spaces.view = None;
            self.state.agent_spaces.view_revision.increment();
            self.state.output_update = true;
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
        if self.session_locked() || !self.input_active() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let previous = runtime.focused_window.clone();
        let seat = runtime.seat.clone();
        let keyboard = runtime.keyboard.clone();
        let (target_id, surface) = match target {
            Some(id) => {
                let Some(window) = self
                    .state
                    .window(id)
                    .filter(|w| w.mapped && w.space == space && w.surface().is_alive())
                else {
                    return false;
                };
                (Some(window.id.clone()), Some(window.surface().clone()))
            }
            None => (None, None),
        };
        if previous == target_id && keyboard.current_focus() == surface {
            return false;
        }
        if let Some(prev_id) = &previous
            && self.state.window(prev_id).is_some()
        {
            self.state.set_window_activation(prev_id, false);
        }
        if let Some(next_id) = &target_id {
            self.state.set_window_activation(next_id, true);
        }
        let client = surface.as_ref().and_then(Resource::client);
        let display = self.state.data_device.display.clone();
        set_data_device_focus::<State>(&display, &seat, client.clone());
        set_primary_focus::<State>(&display, &seat, client);
        if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
            runtime.input_serials.focus(surface.as_ref());
            runtime.focused_window = target_id;
        }
        keyboard.set_focus(&mut self.state, surface.clone(), SERIAL_COUNTER.next_serial());
        let text_input = seat.text_input();
        text_input.leave();
        text_input.set_focus(surface.clone());
        if surface.is_some() {
            text_input.enter();
        }
        self.state.agent_spaces.touch(space);
        self.state.output_update = true;
        true
    }

    pub fn agent_space_pointer_motion(
        &mut self,
        space: SpaceId,
        point: Point<f64, Logical>,
        time: InputTime,
    ) -> bool {
        if !self.input_active() || self.session_locked() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let clamped = runtime.configuration.clamp_input(point);
        let pointer = runtime.pointer.clone();
        let focus = self
            .state
            .agent_surface_under(space, clamped)
            .map(|hit| (hit.surface, hit.origin));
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
        if !self.input_active() || self.session_locked() {
            return false;
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let pointer = runtime.pointer.clone();
        let loc = pointer.current_location();
        if state == ButtonState::Pressed
            && let Some(hit) = self.agent_space_window_under(space, loc)
        {
            self.agent_space_focus_window(space, Some(&hit.window));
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
            .is_some_and(|view| view.space == space)
        {
            self.state.output_update = true;
        }
        true
    }

    pub fn agent_space_pointer_axis(
        &mut self,
        space: SpaceId,
        frame: smithay::input::pointer::AxisFrame,
    ) -> bool {
        if !self.input_active() || self.session_locked() {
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
        if !self.input_active() || self.session_locked() {
            return false;
        }
        if !self.state.agent_spaces.contains(space) {
            return false;
        }
        self.state
            .forward_key_to_agent_space(space, key, state, SERIAL_COUNTER.next_serial(), time)
    }

    pub(super) fn map_takeover_pointer(
        &self,
        space: SpaceId,
        location: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let runtime = self.state.agent_spaces.runtimes.get(&space)?;
        let container = self
            .state
            .outputs
            .focused()
            .map(|output| output.configuration.bounds())
            .unwrap_or_else(|| Rectangle::new((0.0, 0.0).into(), runtime.configuration.bounds().size));
        let (fitted, fit) = fit_rect(container, runtime.configuration.bounds().size)?;
        let raw = Point::from((
            (location.x - fitted.loc.x) / fit,
            (location.y - fitted.loc.y) / fit,
        ));
        Some(runtime.configuration.clamp_input(raw))
    }

    pub fn capture_agent_space_png(
        &mut self,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
    ) -> Result<AgentScreenshot, io::Error> {
        let mut renderer = PixmanRenderer::new().map_err(io::Error::other)?;
        self.capture_agent_space_png_with_renderer(&mut renderer, space, path, advance_frame)
    }

    pub fn capture_agent_space_png_gles(
        &mut self,
        renderer: &mut GlesRenderer,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
    ) -> Result<AgentScreenshot, io::Error> {
        self.prepare_dmabuf_imports(renderer)
            .map_err(io::Error::other)?;
        self.capture_agent_space_png_with_renderer::<GlesRenderer, GlesTexture>(
            renderer,
            space,
            path,
            advance_frame,
        )
    }

    fn capture_agent_space_png_with_renderer<R, T>(
        &mut self,
        renderer: &mut R,
        space: SpaceId,
        path: &Path,
        advance_frame: bool,
    ) -> Result<AgentScreenshot, io::Error>
    where
        R: AppearanceRenderer + Offscreen<T> + ExportMem + Bind<T>,
        R::TextureId: Send + Clone + 'static,
        R::Error: std::error::Error + Send + Sync + 'static,
        <R as ExportMem>::TextureMapping: TextureMapping,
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
        let buffer_size = (config.size.w, config.size.h).into();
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
                .copy_framebuffer(
                    &target,
                    Rectangle::from_size(buffer_size),
                    Fourcc::Argb8888,
                )
                .map_err(io::Error::other)?;
            let flipped = mapping.flipped();
            let raw = renderer.map_texture(&mapping).map_err(io::Error::other)?;
            let width = config.size.w as usize;
            let height = config.size.h as usize;
            let mut rgba = Vec::with_capacity(width * height * 4);
            let rows: Box<dyn Iterator<Item = usize>> = if flipped {
                Box::new((0..height).rev())
            } else {
                Box::new(0..height)
            };
            let pixels = raw.as_chunks::<4>().0;
            for row in rows {
                let start = row * width;
                for &pixel in &pixels[start..start + width] {
                    let value = u32::from_ne_bytes(pixel);
                    rgba.extend_from_slice(&[
                        (value >> 16) as u8,
                        (value >> 8) as u8,
                        value as u8,
                        (value >> 24) as u8,
                    ]);
                }
            }
            rgba
        };
        let mut encoded = Vec::new();
        {
            let mut encoder =
                png::Encoder::new(&mut encoded, config.size.w as u32, config.size.h as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(io::Error::other)?;
            writer.write_image_data(&rgba).map_err(io::Error::other)?;
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        io::Write::write_all(&mut temp, &encoded)?;
        temp.persist(path).map_err(|error| error.error)?;
        self.state.agent_spaces.touch(space);
        Ok(AgentScreenshot {
            width: config.size.w,
            height: config.size.h,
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
        let Some(view) = self.state.agent_spaces.view else {
            return Ok(Vec::new());
        };
        if view.mode == AgentViewMode::Detached {
            return Ok(Vec::new());
        }
        let on_target = output.is_none()
            || self
                .state
                .outputs
                .focused()
                .is_some_and(|focused| Some(&focused.output.downgrade()) == output);
        if !on_target {
            return Ok(Vec::new());
        }
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&view.space) else {
            return Ok(Vec::new());
        };
        let Some(programs) = programs else {
            return Ok(Vec::new());
        };
        let container = target
            .map(|config| config.bounds())
            .or_else(|| {
                self.state
                    .outputs
                    .focused()
                    .map(|focused| focused.configuration.bounds())
            })
            .unwrap_or_else(|| {
                Rectangle::new(geometry.origin.to_f64(), runtime.configuration.bounds().size)
            });
        let agent_size = runtime.configuration.bounds().size;
        let overlay = Overlay {
            programs,
            blur: blur_programs,
            output: geometry.output,
            revision: self.state.agent_spaces.view_revision,
        };
        let mut elements = Vec::new();
        let (box_rect, fit, is_pip) = match view.mode {
            AgentViewMode::Preview => {
                let Some(rect) = pip_container(container, agent_size) else {
                    return Ok(Vec::new());
                };
                let Some((fitted, fit)) = fit_rect(rect, agent_size) else {
                    return Ok(Vec::new());
                };
                (fitted, fit, true)
            }
            AgentViewMode::Observe | AgentViewMode::Takeover => {
                let Some((fitted, fit)) = fit_rect(container, agent_size) else {
                    return Ok(Vec::new());
                };
                (fitted, fit, false)
            }
            AgentViewMode::Detached => return Ok(Vec::new()),
        };

        if is_pip {
            let pip_shape = geometry.shape(box_rect, 8);
            elements.push(overlay.stroke(
                &self.state.agent_spaces.preview_border_id,
                pip_shape,
                2.0,
                [0.16, 0.75, 0.70, 0.92],
            ));
        } else {
            let banner_rect = Rectangle::new(container.loc, (container.size.w, 4.0).into());
            let banner_color = if view.mode == AgentViewMode::Takeover {
                [0.92, 0.62, 0.14, 0.95]
            } else {
                [0.16, 0.75, 0.70, 0.95]
            };
            elements.push(overlay.fill(
                &self.state.agent_spaces.view_banner_id,
                geometry.shape(banner_rect, 0),
                banner_color,
            ));
        }

        let clip_shape = geometry.shape(box_rect, if is_pip { 8 } else { 0 });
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
            let dest_logical = Rectangle::new(
                box_rect.loc + loc.to_f64().upscale(fit),
                geom.size.to_f64().upscale(fit),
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
        }

        if is_pip {
            elements.push(overlay.fill(
                &self.state.agent_spaces.preview_bg_id,
                geometry.shape(box_rect, 8),
                PANEL,
            ));
        } else {
            elements.push(overlay.fill(
                &self.state.agent_spaces.view_backdrop_id,
                geometry.shape(container, 0),
                [0.06, 0.07, 0.09, 1.0],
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
            programs,
            blur_programs,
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
        const AGENT_FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
        let spaces: Vec<_> = self.state.agent_spaces.runtimes.keys().copied().collect();
        let mut flushed = false;
        let mut next_delay: Option<Duration> = None;
        for space in spaces {
            if !self.agent_space_has_pending_frame_callbacks(space) {
                continue;
            }
            let elapsed = self
                .state
                .agent_spaces
                .runtimes
                .get(&space)
                .and_then(|runtime| runtime.last_frame_callback)
                .map(|last| now.saturating_duration_since(last));
            if elapsed.is_none_or(|elapsed| elapsed >= AGENT_FRAME_INTERVAL) {
                if self.send_agent_space_frame_callbacks(
                    space,
                    Duration::from_micros(InputTime::now().micros()),
                ) > 0
                {
                    flushed = true;
                }
                if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                    runtime.last_frame_callback = Some(now);
                }
            } else if let Some(elapsed) = elapsed {
                let remaining = AGENT_FRAME_INTERVAL.saturating_sub(elapsed);
                next_delay = Some(next_delay.map_or(remaining, |cur| cur.min(remaining)));
            }
        }
        if flushed {
            let _ = self.flush();
        }
        next_delay
    }

    fn agent_space_has_pending_frame_callbacks(&self, space: SpaceId) -> bool {
        let pending = std::cell::Cell::new(false);
        let surfaces: Vec<_> = self
            .state
            .windows
            .values()
            .filter(|window| window.mapped && !window.is_minimized() && window.space == space)
            .map(|window| window.surface().clone())
            .collect();
        for root in surfaces {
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
        let surfaces: Vec<_> = self
            .state
            .windows
            .values()
            .filter(|window| window.mapped && !window.is_minimized() && window.space == space)
            .map(|window| window.surface().clone())
            .collect();
        for root in surfaces {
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
        if !self.input_active() || self.session_locked() {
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
                .is_some_and(|view| view.space == space)
            {
                self.state.output_update = true;
            }
            return Ok(true);
        }

        // Validate every character up front so unsupported non-ASCII text produces no partial input.
        let mut keystrokes = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let Some(pair) = ascii_to_evdev(ch) else {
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
        if evdev_codes.is_empty() || !self.input_active() || self.session_locked() {
            return false;
        }
        if !self.state.agent_spaces.contains(space) {
            return false;
        }
        for &evdev in evdev_codes {
            let Some(xkb) = evdev.checked_add(8) else {
                return false;
            };
            if !self.agent_space_keyboard_key(space, Keycode::new(xkb), KeyState::Pressed, time) {
                return false;
            }
        }
        for &evdev in evdev_codes.iter().rev() {
            let xkb = evdev + 8;
            if !self.agent_space_keyboard_key(space, Keycode::new(xkb), KeyState::Released, time) {
                return false;
            }
        }
        true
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
        if !self.input_active()
            || self.session_locked()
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
