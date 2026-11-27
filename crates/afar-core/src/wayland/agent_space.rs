use std::{
    collections::HashMap,
    fs, io,
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
    time::Duration,
};

use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    input::{
        Seat, SeatState,
        keyboard::{FilterResult, KeyboardHandle, Keycode, XkbConfig},
        pointer::{ButtonEvent, MotionEvent, PointerHandle},
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel, WeakOutput},
    reexports::{
        calloop::{EventLoop, Interest, Mode as PollMode, PostAction, RegistrationToken, generic::Generic},
        wayland_server::{
            BindError, Client, DisplayHandle, ListeningSocket, Resource,
            backend::{ClientId, DisconnectReason},
        },
    },
    utils::{Logical, Physical, Point, SERIAL_COUNTER, Size, Transform},
    wayland::{
        compositor::{SurfaceAttributes, TraversalAction, with_surface_tree_downward},
        output::OutputGlobal,
        selection::{data_device::set_data_device_focus, primary_selection::set_primary_focus},
    },
};

use super::{
    ClientState, OutputConfiguration, SpaceId, State, WaylandServer, WindowId, WlSurface,
    appearance::AppearanceRenderer,
    input_activity::InputSerials,
    scene::{SceneElement, SceneHit, WindowHit},
};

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
}

pub(super) struct AgentSpaces {
    display: DisplayHandle,
    loop_: Option<EventLoop<'static, Vec<(UnixStream, SpaceId)>>>,
    listener_count: usize,
    pub(super) runtimes: HashMap<SpaceId, AgentRuntime>,
}

impl AgentSpaces {
    pub(super) fn new(display: &DisplayHandle) -> io::Result<Self> {
        Ok(Self {
            display: display.clone(),
            loop_: Some(EventLoop::try_new()?),
            listener_count: 0,
            runtimes: HashMap::new(),
        })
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

    pub fn destroy_agent_space(&mut self, space: SpaceId) -> bool {
        if !self.state.spaces.is_agent(space) {
            return false;
        }
        let Some(mut runtime) = self.state.agent_spaces.runtimes.remove(&space) else {
            return false;
        };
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
        keyboard.set_focus(&mut self.state, surface, SERIAL_COUNTER.next_serial());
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
        let Some(runtime) = self.state.agent_spaces.runtimes.get(&space) else {
            return false;
        };
        let keyboard = runtime.keyboard.clone();
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(focus) = keyboard.current_focus()
            && let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space)
        {
            runtime.input_serials.record(
                usize::from(state == KeyState::Released),
                serial,
                focus.id(),
            );
        }
        keyboard.input(&mut self.state, key, state, serial, time, |_, _, _| {
            FilterResult::<()>::Forward
        });
        true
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
}
