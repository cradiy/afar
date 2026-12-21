use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fmt, io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use smithay::{
    backend::renderer::utils::{
        Buffer, DamageSnapshot, RendererSurfaceStateUserData, SurfaceView,
        on_commit_buffer_handler, with_renderer_surface_state,
    },
    delegate_dispatch2,
    input::{
        SeatState,
        keyboard::{Error as KeyboardError, KeyboardHandle, XkbConfig},
        pointer::PointerHandle,
    },
    reexports::{
        calloop::generic::Generic,
        wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities,
        wayland_server::{
            Client, Display, ListeningSocket, Resource,
            backend::{
                ClientData, ClientId, DisconnectReason, InitError as DisplayInitError, ObjectId,
            },
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    utils::{Buffer as BufferCoord, Transform},
    wayland::{
        alpha_modifier::AlphaModifierState,
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, TraversalAction, get_children, get_parent, is_sync_subsurface,
            with_states, with_surface_tree_downward,
        },
        cursor_shape::CursorShapeManagerState,
        drm_syncobj::DrmSyncobjCachedState,
        fixes::FixesState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        shell::xdg::XdgShellState,
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
    },
};

mod activation;
mod agent_space;
mod always_on_top;
mod app_menu;
pub mod background;
mod bell;
mod capture;
mod color_management;
mod color_representation;
mod commit_timing;
mod data_device;
mod decoration;
mod desktop_icon;
mod dialog;
mod dmabuf;
mod dock_targets;
mod drm_lease;
mod export_dmabuf;
mod fifo;
mod focus_grab;
mod foreign_toplevel;
mod frame;
mod gamma;
mod global_shortcuts;
mod idle;
mod input_activity;
mod input_method;
mod interaction;
mod keyboard;
mod layer;
mod layout;
mod minimize;
mod motion;
mod observation;
mod operation;
mod output;
mod output_management;
mod output_power;
mod output_scale;
mod overlay;
mod overview;
mod owner_resize;
mod physical_input;
mod pointer;
mod pointer_constraints;
mod pointer_gestures;
mod pointer_warp;
mod popup;
mod presentation;
mod render;
mod scaling;
mod scene;
mod screencopy;
mod screenshot;
mod security_context;
mod session_lock;
mod session_management;
mod shortcut_inhibit;
mod size_constraints;
mod snap_picker;
mod source;
mod space;
mod suspension;
mod switcher;
pub use snap_picker::{
    DividerAxis, EdgeSnapView, SnapAssistView, SnapCell, SnapDivider, SnapDividerDrag,
    SnapDividerView, SnapPickerView,
};
mod syncobj;
mod tablet;
mod tabs;
mod tearing;
mod text;
mod text_v1;
mod titlebar;
mod toplevel_icon;
mod toplevel_management;
mod toplevel_tag;
mod touch;
mod transient_seat;
mod transition;
mod transport;
mod virtual_pointer;
mod window;
mod window_mode;
mod workspace;
mod xwayland;
mod xwm;

pub use agent_space::{
    AgentClipboardRead, AgentScreenshot, AgentScreenshotClip, AgentSpaceLifetime, AgentSpaceMeta,
    AgentView, AgentViewMode, AgentViewOptions, AgentViewRect, AgentViewViewport,
    AgentWindowAction, DEFAULT_AGENT_REFRESH_MILLIHERTZ, MAX_AGENT_REFRESH_MILLIHERTZ,
    MIN_AGENT_REFRESH_MILLIHERTZ,
};
pub use app_menu::AppMenuAddress;
pub(crate) use capture::{
    CaptureContent, CaptureRequest, RenderTarget, ShmReadback, WindowCaptureScene,
};
pub use capture::{BlockOutFrom, BlockOutRule, CaptureDmabufCapabilities, WindowCaptureScenes};
pub use decoration::{EffectiveDecoration, TitlebarRule, glob_match};
pub use dmabuf::DmabufCapabilities;
pub use dock_targets::{DockAppTarget, DockTargetError, DockWindowTarget};
pub use drm_lease::{DrmLeaseConnectorInfo, PendingDrmLeaseRequest};
pub(crate) use fifo::SceneFifo;
pub use frame::FrameCallbacks;
pub use global_shortcuts::{
    WaylandGlobalShortcut, WaylandGlobalShortcutEvent, WaylandShortcutId,
};
pub use idle::SceneVisibility;
pub use interaction::{KeyboardWindowOperation, WindowLayoutResize, WindowMove};
pub use keyboard::{KeyboardAction, KeyboardPress};
pub use layout::{FloatingSnap, LayoutError, LayoutView, WindowPlacement};
pub use motion::{Animations, DockAnimation};
pub use observation::{DesktopChanges, WindowChange};
pub use operation::{OperationError, OperationOutcome, WindowOperation};
pub use output::{OutputConfiguration, OutputDescription, OutputLayoutId, OutputModeSet};
pub use output_management::OutputHardwareChange;
pub use pointer_gestures::{CompositorGestureEvent, SwipeAxis, TouchpadGestureConfig};
pub use space::{SpaceId, SpaceInfo, SpaceKind};
pub use output_scale::{
    ConfiguredOutput, OutputModePreference, OutputScale, OutputScaleError, OutputVrr,
};
pub use overview::OverviewAction;
pub(crate) use pointer::HardwareCursorCandidate;
pub use pointer::CursorImage;
pub use popup::{Popup, PopupId};
pub use presentation::ScenePresentation;
pub use scene::{SceneElement, WindowHit};
pub use screenshot::{CapturedScreenshot, ScreenshotTarget};
pub use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type as ContentType;
pub mod appearance;
pub use appearance::{Appearance, AppearanceRenderer, FocusColorRule, OpacityRule, ShadowStyle};
pub(crate) use session_lock::LockFrame;
pub use size_constraints::WindowSizeConstraints;
pub use source::{WaylandEvent, WaylandSource};
pub use syncobj::ExplicitSyncCapabilities;
pub use tabs::WindowTabGroup;
pub use tearing::TearingHint;
pub use titlebar::{
    TitlebarAlign, TitlebarButtonIcons, TitlebarButtonKind, TitlebarButtonSide,
    TitlebarButtonStyle, TitlebarColors, TitlebarIconSource, TitlebarStyle, TitlebarTheme,
};
pub use toplevel_icon::{IconImage, WindowIcon};
pub use window::{InitialConfigure, Window, WindowId, WindowMapping};
pub use window_mode::{WindowMode, WindowModeAction, WindowPending};
pub use xwayland::{XWaylandEvent, XWaylandExit, XWaylandOptions, XWaylandStatus};

/// A coherent metadata snapshot that holds its committed buffer for a consumer.
/// Pixel storage remains shared; this does not copy the image.
#[derive(Debug, Clone)]
pub struct SurfaceContent {
    pub buffer: Buffer,
    /// Committed client hint, with the same surface transaction as this content.
    pub content_type: ContentType,
    pub view: SurfaceView,
    pub buffer_scale: i32,
    pub buffer_transform: Transform,
    /// Buffer-coordinate history, independent of geometry changes. A history miss
    /// requires full damage; its counter is not a general surface revision.
    pub damage: DamageSnapshot<i32, BufferCoord>,
}

#[derive(Default)]
struct DisconnectedQueue {
    pending: AtomicBool,
    clients: Mutex<Vec<ClientId>>,
}

impl DisconnectedQueue {
    fn push(&self, id: ClientId) {
        self.clients.lock().unwrap().push(id);
        self.pending.store(true, Ordering::Release);
    }

    fn take(&self) -> Vec<ClientId> {
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut guard = self.clients.lock().unwrap();
        self.pending.store(false, Ordering::Release);
        std::mem::take(&mut *guard)
    }
}

/// Owns Wayland connections and live surface identities on the compositor thread.
pub struct WaylandServer {
    transport: transport::Transport,
    listener: Option<Generic<ListeningSocket>>,
    display: Display<State>,
    state: State,
    disconnected_clients: Arc<DisconnectedQueue>,
    retired_output_globals: Vec<output::RetiredOutputGlobal>,
    accepting_clients: bool,
    xwayland: xwayland::Integration,
    virtual_pointer_filter: Option<virtual_pointer::Filter>,
}

#[derive(Debug)]
pub enum InitError {
    Display(DisplayInitError),
    Io(io::Error),
    Keyboard(KeyboardError),
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Display(error) => write!(f, "failed to initialize Wayland display: {error}"),
            Self::Io(error) => write!(f, "failed to initialize Wayland transport: {error}"),
            Self::Keyboard(error) => write!(f, "failed to initialize keyboard: {error}"),
        }
    }
}

impl std::error::Error for InitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Display(error) => error,
            Self::Io(error) => error,
            Self::Keyboard(error) => error,
        })
    }
}

impl WaylandServer {
    /// Registers compositor v6, subcompositor v1, SHM v2 with the two required
    /// formats, and stable xdg-shell v7. Toplevels support maximize and fullscreen;
    /// popups require an eligible parent and an output. Explicit popup grabs
    /// require an authorized seat input serial and parent chain. Seat v9 (afar-seat0) has
    /// keyboard and pointer, with repeat rate 25 Hz and delay 600 ms. The physical
    /// keymap uses libxkbcommon defaults and the standard XKB_DEFAULT_* environment.
    /// Input-timestamps manager v1 provides high-resolution timestamps for timed
    /// events delivered to subscribed keyboard, pointer and touch resources.
    /// xdg-output manager v3 is registered; wl_output v4 is published when the
    /// owner publishes an output.
    /// Wl-fixes v1 allows explicit registry destruction without disconnecting.
    /// Text-input v3, input-method v2 and virtual-keyboard v1 managers use
    /// interface version 1. Only explicitly authorized connections can bind
    /// the input-method and virtual-keyboard managers.
    /// The data-device manager v3 provides client clipboard and pointer/touch drag-and-drop.
    /// Primary-selection manager v1 provides an independent native client selection.
    /// Viewporter v1 and fractional-scale manager v1 share committed surface geometry.
    /// Cursor-shape manager v2 selects named pointer images.
    /// Ext-idle-notifier v2 tracks physical seat activity with one shared timer.
    /// Virtual keyboard replay does not reset input-idle timeouts.
    /// Xdg-activation v1 grants single-use native activation from delivered input,
    /// expiring ten seconds after that input. Seat/output loss revokes these grants.
    /// KDE AppMenu manager v2 associates native surfaces with session-bus menu addresses.
    /// Afar AppMenu manager v1 associates xdg toplevels with session-bus menu addresses.
    /// Xdg-toplevel-icon v1 snapshots names and SHM pixels at assignment and applies them on commit.
    /// Xdg-system-bell v1 provides a short visual border pulse without changing focus.
    /// Ext-workspace v1 exposes interactive desktop workspaces and output membership for unrestricted clients.
    pub fn new() -> Result<Self, InitError> {
        Self::with_keyboard(XkbConfig::default())
    }

    /// Construct the same server with an explicitly selected physical keymap.
    /// Empty fields use libxkbcommon's standard environment defaults. An invalid
    /// configuration fails initialization without substituting another layout.
    pub fn with_keyboard(keymap: XkbConfig<'_>) -> Result<Self, InitError> {
        let display = Display::new().map_err(InitError::Display)?;
        let syncobj = syncobj::SyncobjIntegration::new().map_err(InitError::Io)?;
        let transport = transport::Transport::new(display.as_fd(), syncobj.poll.as_fd())
            .map_err(InitError::Io)?;
        let idle = idle::Idle::new(&display.handle()).map_err(InitError::Io)?;
        let icons = toplevel_icon::Icons::new(&display.handle()).map_err(InitError::Io)?;
        transport.watch(idle.timer.as_fd()).map_err(InitError::Io)?;
        let commit_timing = commit_timing::Timing::new().map_err(InitError::Io)?;
        transport
            .watch(commit_timing.timer.as_fd())
            .map_err(InitError::Io)?;
        let security_context =
            security_context::Contexts::new(&display.handle()).map_err(InitError::Io)?;
        transport
            .watch(security_context.as_fd())
            .map_err(InitError::Io)?;
        let agent_spaces =
            agent_space::AgentSpaces::new(&display.handle()).map_err(InitError::Io)?;
        transport
            .watch(agent_spaces.as_fd())
            .map_err(InitError::Io)?;
        let mut seats = SeatState::new();
        let mut seat =
            seats.new_wl_seat_with_filter(&display.handle(), "afar-seat0", ClientState::is_desktop);
        let pointer = seat.add_pointer();
        let keyboard = seat
            .add_keyboard(keymap, 600, 25)
            .map_err(InitError::Keyboard)?;
        let state = State {
            appearance: Appearance::default(),
            shadow: ShadowStyle::default(),
            client_window_decorations: false,
            client_maximize_requests: true,
            titlebar_style: titlebar::TitlebarStyle::default(),
            titlebar_style_revision: 1,
            titlebar_overrides: Vec::new(),
            block_out_rules: Vec::new(),
            opacity_rules: Vec::new(),
            focus_color_rules: Vec::new(),
            compositor: CompositorState::new_v6::<State>(&display.handle()),
            _fixes: FixesState::new::<State>(&display.handle()),
            shm: ShmState::new::<State>(&display.handle(), []),
            _single_pixel: SinglePixelBufferState::new::<State>(&display.handle()),
            _alpha_modifier: AlphaModifierState::new::<State>(&display.handle()),
            color_management: color_management::ColorManagementState::new(&display.handle()),
            color_representation: color_representation::ColorRepresentationState::new(
                &display.handle(),
            ),
            _content_type: smithay::wayland::content_type::ContentTypeState::new::<State>(
                &display.handle(),
            ),
            _input_timestamps: smithay::wayland::input_timestamps::InputTimestampsState::new::<State>(
                &display.handle(),
            ),
            bell: bell::Bell::new(&display.handle()),
            switcher: switcher::Switcher::default(),
            overview: overview::Overview::default(),
            snap_overlay: snap_picker::SnapOverlay::default(),
            screenshot: screenshot::ScreenshotState::new(),
            tabs: HashMap::new(),
            dock_targets: dock_targets::DockTargets::default(),
            window_sessions: session_management::Sessions::default(),
            hovered_tab_strip: None,
            tab_scroll_accum: 0.0,
            hovered_titlebar: None,
            titlebar_press: None,
            pending_titlebar_action: None,
            last_titlebar_click: None,
            rendering_active: true,
            motion_enabled: false,
            animations: Animations::default(),
            closing: Vec::new(),
            xwayland_shell: None,
            xwayland_keyboard_grab: None,
            xwayland_client: None,
            xwm: None,
            x11_keys: None,
            x11_ids: HashMap::new(),
            xwm_setup: None,
            xwm_error: None,
            _decorations: smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<State>(
                &display.handle(),
            ),
            kde_decorations:
                smithay::wayland::shell::kde::decoration::KdeDecorationState::new::<State>(
                    &display.handle(),
                    smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode::Server,
                ),
            kde_surface_decorations: HashMap::new(),
            xdg_shell: XdgShellState::new_with_capabilities::<State>(
                &display.handle(),
                [
                    WmCapabilities::Maximize,
                    WmCapabilities::Fullscreen,
                    WmCapabilities::Minimize,
                ],
            ),
            foreign_toplevels: foreign_toplevel::Toplevels::new(&display.handle())
                .map_err(InitError::Io)?,
            xdg_foreign: XdgForeignState::new::<State>(&display.handle()),
            _dialogs: smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<State>(
                &display.handle(),
            ),
            _toplevel_tags: smithay::wayland::xdg_toplevel_tag::XdgToplevelTagManager::new::<State>(
                &display.handle(),
            ),
            dialog_focus_dirty: false,
            management: toplevel_management::Management::new(&display.handle()),
            _output_manager: smithay::wayland::output::OutputManagerState::new_with_xdg_output::<
                State,
            >(&display.handle()),
            _cursor_shape: CursorShapeManagerState::new::<State>(&display.handle()),
            relative_pointer: None,
            virtual_pointers: virtual_pointer::Pointers::default(),
            security_context,
            pointer_warp: None,
            pointer_constraints: pointer_constraints::Constraints::default(),
            pointer_gestures: pointer_gestures::Gestures::default(),
            touch: touch::Touch::default(),
            transient_seats: transient_seat::TransientSeats::new(&display.handle()),
            tablets: tablet::Tablets::new(&display.handle()),
            presentation: None,
            session_lock: session_lock::Lock::default(),
            layers: layer::Layers::new(&display.handle()),
            background: None,
            _viewporter: smithay::wayland::viewporter::ViewporterState::new::<State>(
                &display.handle(),
            ),
            _fractional_scale: smithay::wayland::fractional_scale::FractionalScaleManagerState::new::<
                State,
            >(&display.handle()),
            outputs: output::Outputs::default(),
            output_power: output_power::Power::default(),
            output_management: None,
            cursor_output_dirty: false,
            hide_cursor_when_typing: false,
            cursor_hidden_by_typing: false,
            input_configuration: Arc::new(crate::backend::InputConfiguration::default()),
            pointer_touchpads: Vec::new(),
            surfaces: HashMap::new(),
            spaces: space::Spaces::new(),
            workspaces: workspace::Workspaces::new(&display.handle()),
            agent_spaces,
            windows: HashMap::new(),
            x11_override_redirect: HashMap::new(),
            x11_override_redirect_order: Vec::new(),
            mapping_sequence: 0,
            app_menu_sequence: 0,
            mapped_order: Vec::new(),
            observations: None,
            popups: HashMap::new(),
            popup_order: HashMap::new(),
            popup_grab: None,
            focus_grabs: focus_grab::FocusGrabs::new(&display.handle()),
            global_shortcuts: global_shortcuts::GlobalShortcuts::new(&display.handle()),
            keyboard_trigger: None,
            pointer_trigger: None,
            key_filter: keyboard::KeyFilter::default(),
            shortcuts_inhibit: KeyboardShortcutsInhibitState::new::<State>(&display.handle()),
            keyboard_repeat: (25, 600),
            input_method: input_method::InputMethod::new(&display.handle(), keyboard.keymap_file()),
            text_input_v1: text_v1::TextInputV1State::new(&display.handle()),
            data_device: data_device::DataDevice::new(&display.handle()),
            activation: activation::Activation::new(&display.handle()),
            input_serials: input_activity::InputSerials::default(),
            idle,
            icons,
            gamma: gamma::Gamma::default(),
            drm_lease: drm_lease::DrmLease::new(&display.handle()),
            capture: None,
            output_capture_damage: capture::damage::OutputDamage::default(),
            capture_dmabuf: None,
            export_dmabuf: None,
            screencopy: None,
            commit_timing,
            fifo: fifo::Fifo::default(),
            tearing_control: tearing::TearingControl::default(),
            dmabuf: dmabuf::DmabufIntegration::default(),
            syncobj,
            seat,
            stacking: Vec::new(),
            pinned_windows: HashSet::new(),
            sticky_windows: HashSet::new(),
            scratchpad_windows: HashMap::new(),
            active_scratchpad: None,
            floating_above_tiled: false,
            seats,
            physical_leds: keyboard.led_state(),
            keyboard,
            pointer,
            input_activity: InputActivity::Enabled,
            pointer_present: false,
            pointer_bounds_dirty: None,
            pointer_focus_window: None,
            cursor: CursorImage::Named(smithay::input::pointer::CursorIcon::Default),
            interaction: None,
            magnetic_snap_distance: 0,
            move_drop: None,
            move_preview: None,
            layout_resize_finished: None,
            keyboard_focus: None,
            output_update: false,
            placement_update: false,
            defer_initial_configure: false,
            pending_initial_configures: Vec::new(),
        };
        app_menu::register(&display.handle());
        always_on_top::register(&display.handle());
        Ok(Self {
            transport,
            listener: None,
            display,
            state,
            disconnected_clients: Arc::new(DisconnectedQueue::default()),
            retired_output_globals: Vec::new(),
            accepting_clients: true,
            xwayland: xwayland::Integration::new(),
            virtual_pointer_filter: None,
        })
    }

    pub fn set_magnetic_snap_distance(&mut self, distance: i32) {
        self.state.magnetic_snap_distance = distance.clamp(0, 64);
    }

    /// Takes ownership of an already accepted client connection.
    pub fn insert_client(&mut self, stream: UnixStream) -> io::Result<Client> {
        self.insert_client_with_state(stream, None, None)
    }

    fn insert_client_in_context(
        &mut self,
        stream: UnixStream,
        security_context: Option<Arc<smithay::wayland::security_context::SecurityContext>>,
    ) -> io::Result<Client> {
        self.insert_client_with_state(stream, security_context, None)
    }

    fn insert_client_with_state(
        &mut self,
        stream: UnixStream,
        security_context: Option<Arc<smithay::wayland::security_context::SecurityContext>>,
        space: Option<space::SpaceId>,
    ) -> io::Result<Client> {
        if !self.accepting_clients {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wayland server has shut down",
            ));
        }
        let socket = stream.try_clone()?;
        let client = self.display.handle().insert_client(
            stream,
            Arc::new(ClientState {
                compositor: CompositorClientState::default(),
                security_context,
                space,
                disconnected_clients: self.disconnected_clients.clone(),
            }),
        )?;
        self.transport.insert(client.id(), socket);
        Ok(client)
    }

    /// Dispatches readable requests and disconnects, then flushes outgoing events.
    pub fn dispatch(&mut self) -> io::Result<usize> {
        self.accept_security_context_clients()?;
        self.accept_agent_space_clients()?;
        let dispatched = self.display.dispatch_clients(&mut self.state)?;
        self.flush()?;
        Ok(dispatched)
    }

    /// Consumes a coalesced output update after effective commits or surface
    /// removal. Frame-callback-only commits also need a scheduling opportunity;
    /// the damage tracker may still skip drawing. WaylandSource consumes this
    /// flag when delivering its event to the compositor owner.
    pub fn take_output_update(&mut self) -> bool {
        std::mem::take(&mut self.state.output_update)
    }

    /// Consumes coalesced owner placement/focus work. Mapping, removal, output
    /// bounds, validated activation and completed interactions require this work.
    /// Ordinary pixel and cursor commits do not. Imports may apply blocked commits during an owner
    /// callback, after WaylandSource captured its event.
    pub fn take_placement_update(&mut self) -> bool {
        std::mem::take(&mut self.state.placement_update)
    }

    /// Flushes outgoing events and retires clients disconnected outside dispatch.
    pub fn flush(&mut self) -> io::Result<()> {
        loop {
            self.retire_disconnected_clients()?;
            for global in self.state.transient_seats.take_retired_globals() {
                self.retire_global(global);
            }
            self.dispatch_virtual_pointers();
            self.drive_xwayland()?;
            self.state.refresh_workspaces();
            self.state.refresh_session_lock();
            self.state.refresh_bell();
            self.state.refresh_layer_focus();
            if std::mem::take(&mut self.state.dialog_focus_dirty) {
                self.state.refresh_dialog_focus();
            }
            self.state.refresh_input_method();
            self.state.refresh_drag();
            self.state.apply_constraint_hint();
            if self.state.input_method.pointer_dirty {
                self.state
                    .refresh_pointer(smithay::backend::input::InputTime::now());
            }
            self.state.refresh_cursor_output();
            self.state.refresh_output_captures();
            self.resolve_gamma()?;
            self.state.refresh_gamma();
            self.state.flush_color_management();
            self.refresh_idle_inhibition();
            self.state.idle.refresh()?;
            self.transport
                .flush(&mut self.display.handle().backend_handle())?;
            self.retire_disconnected_clients()?;
            if !self.state.virtual_pointers.pending() {
                return Ok(());
            }
        }
    }

    /// Stops accepting clients and runs resource destructors before display
    /// teardown, without dispatching queued requests. Existing consumer buffer
    /// holds remain valid. Repeated shutdown is harmless; it cannot be resumed.
    pub fn shutdown(&mut self) -> io::Result<()> {
        if self.accepting_clients
            && let Err(error) = self.state.save_window_sessions()
        {
            log::warn!("Could not save application window sessions: {error}");
        }
        self.accepting_clients = false;
        self.close_input();
        self.stop_xwayland()?;
        while let Some(identity) = self.output_identity() {
            self.remove_output(&identity);
        }
        self.disable_dmabuf();
        // Generic unregisters the descriptor before the socket removes its paths.
        self.listener.take();
        self.state.security_context.stop(&self.transport)?;
        self.state.agent_spaces.stop(&self.transport)?;
        let spaces: Vec<_> = self.state.agent_spaces.runtimes.keys().copied().collect();
        for space in spaces {
            self.destroy_agent_space(space);
        }
        let backend = self.display.handle().backend_handle();
        let mut clients = Vec::new();
        backend.with_all_clients(|id| clients.push(id));
        for id in clients {
            backend.kill_client(id, DisconnectReason::ConnectionClosed);
        }
        self.retire_disconnected_clients()?;
        for global in self.state.transient_seats.take_retired_globals() {
            self.retire_global(global);
        }
        self.dispatch_virtual_pointers();
        self.refresh_idle_inhibition();
        self.state.idle.refresh()
    }

    fn retire_disconnected_clients(&mut self) -> io::Result<()> {
        let mut disconnected = self.disconnected_clients.take();
        if let Some(id) = self.retire_xwayland_connection() {
            disconnected.push(id);
        }
        if !disconnected.is_empty() {
            self.state.workspaces.mark_dirty();
            self.state
                .dmabuf
                .retire_disconnected(&self.display.handle());
        }
        for id in &disconnected {
            self.transport.retire(id)?;
        }
        if let Some(id) = disconnected.first().cloned() {
            // Single-client dispatch drains all backend destructors even when no
            // socket is readable. A killed client returns BrokenPipe; an already
            // retired identity returns InvalidInput. Both complete that cleanup.
            match self
                .display
                .backend()
                .dispatch_single_client(&mut self.state, id)
            {
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::InvalidInput
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        if !disconnected.is_empty() {
            self.state.icons.retire(&disconnected);
            self.state.agent_spaces.retire_clients(&disconnected);
            self.retire_output_clients(&disconnected);
        }
        self.resolve_acquires()?;
        self.resolve_timed_commits()?;
        self.resolve_fifos();
        Ok(())
    }

    /// Resolves a backend identity, including its client and object generation.
    pub fn surface(&self, id: &ObjectId) -> Option<&WlSurface> {
        self.state.surfaces.get(id)
    }

    pub fn surfaces(&self) -> impl ExactSizeIterator<Item = &WlSurface> {
        self.state.surfaces.values()
    }

    /// Reads effective content and geometry together, holding the buffer for use.
    ///
    /// The hold survives content replacement and surface destruction. The last
    /// holder releases the buffer; pending and synchronized cached attachments
    /// are not exposed before they take effect. This does not copy pixel data.
    pub fn surface_content(&self, id: &ObjectId) -> Option<SurfaceContent> {
        let surface = self.surface(id)?;
        let content_type = smithay::wayland::compositor::with_states(surface, |states| {
            use smithay::wayland::content_type::ContentTypeSurfaceCachedState;

            if states.cached_state.has::<ContentTypeSurfaceCachedState>() {
                *states
                    .cached_state
                    .get::<ContentTypeSurfaceCachedState>()
                    .current()
                    .content_type()
            } else {
                ContentType::None
            }
        });
        with_renderer_surface_state(surface, |state| {
            Some(SurfaceContent {
                buffer: state.buffer()?.clone(),
                content_type,
                view: state.view().expect("committed buffers have a surface view"),
                buffer_scale: state.buffer_scale(),
                buffer_transform: state.buffer_transform(),
                damage: state.damage(),
            })
        })
        .flatten()
    }
}

impl Drop for WaylandServer {
    fn drop(&mut self) {
        // Backend dispatch runs destructors even if its final I/O fails. Call
        // shutdown explicitly when its I/O error must be reported to the owner.
        let _ = self.shutdown();
    }
}

impl AsFd for WaylandServer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.transport.as_fd()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum InputActivity {
    Enabled,
    Suspended,
    Closed,
}

struct State {
    _fixes: FixesState,
    appearance: Appearance,
    shadow: ShadowStyle,
    client_window_decorations: bool,
    client_maximize_requests: bool,
    titlebar_style: titlebar::TitlebarStyle,
    titlebar_style_revision: u64,
    titlebar_overrides: Vec<decoration::TitlebarRule>,
    block_out_rules: Vec<capture::BlockOutRule>,
    opacity_rules: Vec<appearance::OpacityRule>,
    focus_color_rules: Vec<appearance::FocusColorRule>,
    compositor: CompositorState,
    shm: ShmState,
    _single_pixel: SinglePixelBufferState,
    _alpha_modifier: AlphaModifierState,
    color_management: color_management::ColorManagementState,
    color_representation: color_representation::ColorRepresentationState,
    _content_type: smithay::wayland::content_type::ContentTypeState,
    _input_timestamps: smithay::wayland::input_timestamps::InputTimestampsState,
    bell: bell::Bell,
    switcher: switcher::Switcher,
    overview: overview::Overview,
    snap_overlay: snap_picker::SnapOverlay,
    screenshot: screenshot::ScreenshotState,
    tabs: HashMap<smithay::output::WeakOutput, tabs::OutputTabs>,
    dock_targets: dock_targets::DockTargets,
    window_sessions: session_management::Sessions,
    hovered_tab_strip: Option<(WindowId, Option<usize>)>,
    tab_scroll_accum: f64,
    hovered_titlebar: Option<(WindowId, titlebar::TitlebarPart)>,
    titlebar_press: Option<titlebar::TitlebarPress>,
    pending_titlebar_action: Option<titlebar::PendingTitlebarAction>,
    last_titlebar_click: Option<(WindowId, std::time::Instant, smithay::utils::Point<f64, smithay::utils::Logical>)>,
    rendering_active: bool,
    motion_enabled: bool,
    animations: Animations,
    closing: Vec<transition::Closing>,
    xdg_shell: XdgShellState,
    _decorations: smithay::wayland::shell::xdg::decoration::XdgDecorationState,
    kde_decorations: smithay::wayland::shell::kde::decoration::KdeDecorationState,
    kde_surface_decorations: HashMap<ObjectId, decoration::KdeSurfaceDecoration>,
    foreign_toplevels: foreign_toplevel::Toplevels,
    xdg_foreign: XdgForeignState,
    _dialogs: smithay::wayland::shell::xdg::dialog::XdgDialogState,
    _toplevel_tags: smithay::wayland::xdg_toplevel_tag::XdgToplevelTagManager,
    dialog_focus_dirty: bool,
    management: toplevel_management::Management,
    xwayland_shell: Option<smithay::wayland::xwayland_shell::XWaylandShellState>,
    xwayland_keyboard_grab:
        Option<smithay::wayland::xwayland_keyboard_grab::XWaylandKeyboardGrabState>,
    xwayland_client: Option<smithay::reexports::wayland_server::Client>,
    xwm: Option<smithay::xwayland::X11Wm>,
    x11_keys: Option<keyboard::PendingKeys>,
    x11_ids: HashMap<u32, std::sync::Weak<()>>,
    xwm_setup: Option<Result<smithay::xwayland::xwm::PreparedX11Wm, String>>,
    xwm_error: Option<String>,
    surfaces: HashMap<ObjectId, WlSurface>,
    spaces: space::Spaces,
    workspaces: workspace::Workspaces,
    agent_spaces: agent_space::AgentSpaces,
    windows: HashMap<ObjectId, Window>,
    x11_override_redirect: HashMap<ObjectId, xwm::X11OverrideRedirect>,
    x11_override_redirect_order: Vec<ObjectId>,
    mapping_sequence: u64,
    app_menu_sequence: u64,
    mapped_order: Vec<WindowId>,
    observations: Option<DesktopChanges>,
    popups: HashMap<ObjectId, Popup>,
    popup_order: HashMap<ObjectId, Vec<PopupId>>,
    popup_grab: Option<popup::PopupGrab>,
    focus_grabs: focus_grab::FocusGrabs,
    global_shortcuts: global_shortcuts::GlobalShortcuts,
    keyboard_trigger: Option<input_activity::Trigger>,
    pointer_trigger: Option<input_activity::Trigger>,
    key_filter: keyboard::KeyFilter,
    shortcuts_inhibit: KeyboardShortcutsInhibitState,
    keyboard_repeat: (i32, i32),
    input_method: input_method::InputMethod,
    text_input_v1: text_v1::TextInputV1State,
    data_device: data_device::DataDevice,
    activation: activation::Activation,
    input_serials: input_activity::InputSerials,
    idle: idle::Idle,
    icons: toplevel_icon::Icons,
    gamma: gamma::Gamma,
    drm_lease: drm_lease::DrmLease,
    capture: Option<capture::Capture>,
    output_capture_damage: capture::damage::OutputDamage,
    capture_dmabuf: Option<capture::CaptureDmabufCapabilities>,
    export_dmabuf: Option<export_dmabuf::Exports>,
    screencopy: Option<screencopy::Screencopy>,
    commit_timing: commit_timing::Timing,
    fifo: fifo::Fifo,
    tearing_control: tearing::TearingControl,
    dmabuf: dmabuf::DmabufIntegration,
    syncobj: syncobj::SyncobjIntegration,
    seat: smithay::input::Seat<Self>,
    // Back to front; only mapped windows with an accepted placement.
    stacking: Vec<WindowId>,
    pinned_windows: HashSet<WindowId>,
    sticky_windows: HashSet<WindowId>,
    scratchpad_windows: HashMap<WindowId, String>,
    active_scratchpad: Option<String>,
    floating_above_tiled: bool,
    seats: SeatState<Self>,
    keyboard: KeyboardHandle<Self>,
    physical_leds: smithay::input::keyboard::LedState,
    virtual_pointers: virtual_pointer::Pointers,
    security_context: security_context::Contexts,
    relative_pointer: Option<smithay::wayland::relative_pointer::RelativePointerManagerState>,
    pointer_warp: Option<smithay::wayland::pointer_warp::PointerWarpManager>,
    pointer_constraints: pointer_constraints::Constraints,
    pointer_gestures: pointer_gestures::Gestures,
    touch: touch::Touch,
    transient_seats: transient_seat::TransientSeats,
    tablets: tablet::Tablets,
    presentation: Option<smithay::wayland::presentation::PresentationState>,
    session_lock: session_lock::Lock,
    layers: layer::Layers,
    background: Option<background::Background>,
    pointer: PointerHandle<Self>,
    input_activity: InputActivity,
    pointer_present: bool,
    pointer_bounds_dirty: Option<smithay::output::WeakOutput>,
    pointer_focus_window: Option<window::WindowId>,
    cursor: CursorImage,
    interaction: Option<interaction::Interaction>,
    magnetic_snap_distance: i32,
    move_drop: Option<WindowMove>,
    move_preview: Option<interaction::MovePreview>,
    layout_resize_finished: Option<WindowLayoutResize>,
    _output_manager: smithay::wayland::output::OutputManagerState,
    _cursor_shape: CursorShapeManagerState,
    outputs: output::Outputs,
    output_power: output_power::Power,
    output_management: Option<output_management::Management>,
    _viewporter: smithay::wayland::viewporter::ViewporterState,
    _fractional_scale: smithay::wayland::fractional_scale::FractionalScaleManagerState,
    cursor_output_dirty: bool,
    hide_cursor_when_typing: bool,
    cursor_hidden_by_typing: bool,
    input_configuration: Arc<crate::backend::InputConfiguration>,
    pointer_touchpads: Vec<(smithay::reexports::input::Device, bool)>,
    keyboard_focus: Option<scene::SceneOwner>,
    output_update: bool,
    placement_update: bool,
    defer_initial_configure: bool,
    pending_initial_configures: Vec<window::WindowId>,
}

struct ClientState {
    security_context: Option<Arc<smithay::wayland::security_context::SecurityContext>>,
    space: Option<space::SpaceId>,
    compositor: CompositorClientState,
    disconnected_clients: Arc<DisconnectedQueue>,
}

impl ClientState {
    fn is_unrestricted(client: &Client) -> bool {
        client
            .get_data::<Self>()
            .is_some_and(|data| data.security_context.is_none() && data.space.is_none())
    }
    fn is_native(client: &Client) -> bool {
        client.get_data::<Self>().is_some()
    }
    fn is_desktop(client: &Client) -> bool {
        client
            .get_data::<Self>()
            .is_none_or(|data| data.space.is_none())
    }
    pub(super) fn space(client: &Client) -> Option<space::SpaceId> {
        client.get_data::<Self>().and_then(|data| data.space)
    }
}

impl ClientData for ClientState {
    fn disconnected(&self, id: ClientId, _reason: DisconnectReason) {
        self.disconnected_clients.push(id);
    }
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        xwayland::compositor_state(client)
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.surfaces.insert(surface.id(), surface.clone());
        self.refresh_surface_preferences(surface);
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(
            surface,
            dmabuf::block_unverified_buffer,
        );
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(
            surface,
            syncobj::block_acquire,
        );
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(
            surface,
            commit_timing::block_timestamp,
        );
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(surface, fifo::track);
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        let mut root = parent.clone();
        while let Some(ancestor) = get_parent(&root) {
            root = ancestor;
        }
        if let Some(window) = self.windows.get_mut(&root.id()) {
            window.cached_fast_hit_rect = None;
            window.surface_generation = window.surface_generation.wrapping_add(1);
        }
        self.refresh_surface_tree_preferences(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        let surface_id = surface.id();
        // Fast path for steady-state native toplevel pixel flips (no subsurfaces,
        // already mapped, unchanged view/geometry/input-region/limits, no active
        // resize/mode transition/popup-IME/focus-grab/pointer-constraint).
        let fast_candidate = self.windows.get(&surface_id).is_some_and(|window| {
            window.mapped
                && window.native().is_some()
                && window.resize.is_none()
                && window.owner_resize.is_none()
                && !window.is_changing_mode()
        }) && get_parent(surface).is_none()
            && get_children(surface).is_empty()
            && !self.input_method.has_popup()
            && !self.focus_grab_active()
            && self.pointer_constraints.is_idle();

        if fast_candidate {
            let (replaced_buffer, pre_view) = with_states(surface, |states| {
                let new_buf = match &states.cached_state.get::<SurfaceAttributes>().current().buffer
                {
                    Some(BufferAssignment::NewBuffer(buffer)) => Some(buffer.id()),
                    _ => None,
                };
                let explicit = states.cached_state.has::<DrmSyncobjCachedState>() && {
                    let mut guard = states.cached_state.get::<DrmSyncobjCachedState>();
                    let syncobj = guard.current();
                    syncobj.acquire_point.is_some() || syncobj.release_point.is_some()
                };
                let (old_view, had_different_buffer) = states
                    .data_map
                    .get::<RendererSurfaceStateUserData>()
                    .map(|data| {
                        let guard = data.lock().unwrap();
                        let diff = new_buf.is_some_and(|new_id| {
                            guard
                                .buffer()
                                .is_some_and(|old| explicit || old.id() != new_id)
                        });
                        (guard.view(), diff)
                    })
                    .unwrap_or((None, false));
                (had_different_buffer, old_view)
            });
            on_commit_buffer_handler::<Self>(surface);
            if !self.validate_color_representation(surface) {
                return;
            }
            let (post_view, post_has_buffer, post_xdg_geom, post_limits, input_unchanged) = {
                let cached_input = &self.windows[&surface_id].cached_input_region;
                with_states(surface, |states| {
                    let (view, has_buf) = states
                        .data_map
                        .get::<RendererSurfaceStateUserData>()
                        .map(|data| {
                            let guard = data.lock().unwrap();
                            (guard.view(), guard.buffer().is_some())
                        })
                        .unwrap_or((None, false));
                    let (xdg_geom, limits) = {
                        let mut guard = states
                            .cached_state
                            .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                        let current = guard.current();
                        (current.geometry, (current.min_size, current.max_size))
                    };
                    let input_same = {
                        let mut guard = states.cached_state.get::<SurfaceAttributes>();
                        match (&guard.current().input_region, cached_input) {
                            (None, None) => true,
                            (Some(a), Some(b)) => {
                                a.rects.len() == b.rects.len()
                                    && a.rects.iter().zip(&b.rects).all(|((ka, ra), (kb, rb))| {
                                        ra == rb
                                            && matches!(
                                                (ka, kb),
                                                (
                                                    smithay::wayland::compositor::RectangleKind::Add,
                                                    smithay::wayland::compositor::RectangleKind::Add,
                                                ) | (
                                                    smithay::wayland::compositor::RectangleKind::Subtract,
                                                    smithay::wayland::compositor::RectangleKind::Subtract,
                                                )
                                            )
                                    })
                            }
                            _ => false,
                        }
                    };
                    (view, has_buf, xdg_geom, limits, input_same)
                })
            };
            let post_last_acked = self.windows[&surface_id]
                .native()
                .unwrap()
                .with_cached_state(|state| state.last_acked.is_some());
            let post_geom = (post_has_buffer && post_last_acked).then(|| {
                let bounds = post_view.map_or_else(
                    || smithay::utils::Rectangle::new((0, 0).into(), (0, 0).into()),
                    |view| {
                        smithay::utils::Rectangle::new((0, 0).into(), (0, 0).into())
                            .merge(smithay::utils::Rectangle::new(view.offset, view.dst))
                    },
                );
                post_xdg_geom
                    .and_then(|geom| geom.intersection(bounds))
                    .unwrap_or(bounds)
            });
            let window = &self.windows[&surface_id];
            let unchanged = post_has_buffer
                && post_last_acked
                && pre_view == post_view
                && window.cached_content_geometry == post_geom
                && window.layout_limits == Some(post_limits)
                && input_unchanged;
            if unchanged {
                let window = self.windows.get_mut(&surface_id).unwrap();
                window.surface_generation = window.surface_generation.wrapping_add(1);
                if replaced_buffer {
                    window.visual.invalidate_frame();
                }
                self.commit_fifo(surface);
                self.pointer_constraints.surface_committed(&surface_id);
                if self.pointer_constraints.is_dirty() {
                    self.refresh_pointer(smithay::backend::input::InputTime::now());
                }
                self.commit_icon(surface);
                if !self.agent_spaces.runtimes.is_empty() {
                    self.note_agent_space_commit(surface);
                }
                self.output_update = true;
                return;
            }
            // Fall through to general path (buffer handler & color representation already ran).
            if replaced_buffer {
                self.invalidate_surface_visual_frame(surface);
            }
            self.finish_commit_after_buffer(surface, &surface_id);
            return;
        }

        let replaced_buffer = surface_tree_replaces_buffer(surface);
        on_commit_buffer_handler::<Self>(surface);
        if !self.validate_color_representation(surface) {
            return;
        }
        if replaced_buffer {
            self.invalidate_surface_visual_frame(surface);
        }
        self.finish_commit_after_buffer(surface, &surface_id);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let parent_root = (root != *surface).then(|| root.id());
        self.idle.forget_inhibiting_surface(&surface.id());
        self.syncobj.retire_surface(surface);
        self.commit_timing.retire_surface(surface);
        self.fifo.retire_surface(&surface.id());
        self.retire_output_surface(surface);
        self.surfaces.remove(&surface.id());
        self.remove_layer(&surface.id());
        self.remove_window(&surface.id());
        self.retire_kde_decoration(&surface.id());
        self.remove_x11_override_redirect(&surface.id());
        self.remove_popup(&surface.id(), false);
        self.retire_focus_grab_surface(&surface.id());
        self.retire_transient_seat_surface(&surface.id());
        self.retire_text_input_v1_surface(&surface.id());
        self.retire_input_popup(surface);
        self.retire_cursor(&surface.id());
        self.retire_tablet_cursor(&surface.id());
        if let Some(root_id) = parent_root
            && self.refresh_window_content_geometry(&root_id)
        {
            self.observe_surface(&root_id, WindowChange::Geometry);
        }
        self.refresh_popup_parents(surface);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.output_update = true;
    }

    fn subsurface_destroyed(&mut self, surface: &WlSurface, parent: &WlSurface) {
        let mut root = parent.clone();
        while let Some(ancestor) = get_parent(&root) {
            root = ancestor;
        }
        if self.refresh_window_content_geometry(&root.id()) {
            self.observe_surface(&root.id(), WindowChange::Geometry);
        }
        self.refresh_popup_parents(parent);
        self.refresh_surface_suspension(parent);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.refresh_output_tree(parent);
        self.refresh_output_tree(surface);
        self.output_update = true;
    }
}

impl State {
    fn finish_commit_after_buffer(&mut self, surface: &WlSurface, surface_id: &ObjectId) {
        self.commit_fifo(surface);
        self.commit_layer(surface);
        self.pointer_constraints.surface_committed(surface_id);
        let mapping_changed = self.commit_window(surface);
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let root_id = root.id();
        let geom_changed = self.refresh_window_content_geometry(&root_id);
        self.commit_x11_override_redirect(surface);
        self.commit_icon(surface);
        self.commit_resize(surface);
        self.commit_mode(surface);
        self.commit_owner_resize(surface);
        if geom_changed || mapping_changed {
            self.observe_surface(&root_id, WindowChange::Geometry);
        }
        self.commit_popup(surface);
        self.sync_focus_grab();
        self.note_agent_space_commit(surface);
        self.refresh_input_popup();
        self.cursor_commit(surface);
        self.drag_icon_commit(surface);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.refresh_output_tree(surface);
        self.refresh_surface_suspension(surface);
        if mapping_changed {
            self.refresh_surface_tree_preferences(surface);
            self.refresh_foreign_toplevel(surface_id);
        }
        self.output_update = true;
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl XdgForeignHandler for State {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign
    }
}

impl State {
    fn invalidate_surface_visual_frame(&self, surface: &WlSurface) {
        match self.surface_owner(surface) {
            Some(scene::SceneOwner::Window(id)) => {
                if let Some(window) = self.windows.get(&id.surface) {
                    window.visual.invalidate_frame();
                }
            }
            Some(scene::SceneOwner::Layer(id)) => {
                if let Some(layer) = self.layer(&id) {
                    layer.visual.invalidate_frame();
                }
            }
            None => {}
        }
    }
}

fn surface_tree_replaces_buffer(surface: &WlSurface) -> bool {
    let root_unmapping = with_states(surface, |states| {
        matches!(
            states.cached_state.get::<SurfaceAttributes>().current().buffer,
            Some(BufferAssignment::Removed)
        )
    });
    if root_unmapping {
        return false;
    }
    let sync = is_sync_subsurface(surface);
    let replaced = Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| {
            if replaced.get() || sync {
                TraversalAction::SkipChildren
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, states, _| {
            if replaced.get() {
                return;
            }
            let Some(new_buffer_id) = ({
                let mut guard = states.cached_state.get::<SurfaceAttributes>();
                match &guard.current().buffer {
                    Some(BufferAssignment::NewBuffer(buffer)) => Some(buffer.id()),
                    _ => None,
                }
            }) else {
                return;
            };
            let explicit = states.cached_state.has::<DrmSyncobjCachedState>()
                && {
                    let mut guard = states.cached_state.get::<DrmSyncobjCachedState>();
                    let syncobj = guard.current();
                    syncobj.acquire_point.is_some() || syncobj.release_point.is_some()
                };
            let had_different_buffer = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|data| {
                    data.lock()
                        .unwrap()
                        .buffer()
                        .map(|old| explicit || old.id() != new_buffer_id)
                })
                .unwrap_or(false);
            if had_different_buffer {
                replaced.set(true);
            }
        },
        |_, _, _| !replaced.get(),
    );
    replaced.get()
}

fn post_no_memory(
    display: &smithay::reexports::wayland_server::DisplayHandle,
    client: ClientId,
    message: String,
) {
    let backend = display.backend_handle();
    let mut display_object = None;
    backend
        .with_all_objects_for(client, |object| {
            if object.protocol_id() == 1 {
                display_object = Some(object);
            }
        })
        .expect("resource error is reported while dispatching a live client");
    backend.post_error(
        display_object.expect("live client has wl_display"),
        2, // wl_display.error.no_memory; wl_display is owned by the backend.
        std::ffi::CString::new(message).unwrap(),
    );
}

delegate_dispatch2!(State);

#[cfg(test)]
mod tests;
