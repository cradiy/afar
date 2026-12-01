use super::{ClientState, WaylandServer};
use rustix::{
    event::{Timespec, epoll},
    process::{Pid, PidfdFlags, pidfd_open},
    time::{
        Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, timerfd_create,
        timerfd_settime,
    },
};
use smithay::{
    reexports::wayland_server::{
        Client,
        backend::{ClientId, DisconnectReason},
    },
    wayland::compositor::CompositorClientState,
    xwayland::{XWayland, XWaylandClientData},
};
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{self, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

/// Owner-selected process and startup deadline. This is not a configuration schema.
pub struct XWaylandOptions {
    pub executable: PathBuf,
    pub runtime_directory: PathBuf,
    pub startup_timeout: Duration,
    pub stderr: Stdio,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandStatus {
    Stopped,
    Starting,
    Ready,
    Stopping,
}
#[derive(Debug)]
pub enum XWaylandExit {
    Requested,
    StartupTimeout,
    StartupFailed(String),
    ConnectionClosed,
    Unexpected,
    WindowManagerFailed(String),
}
#[derive(Debug)]
pub enum XWaylandEvent {
    Ready {
        display: String,
        xauthority: PathBuf,
    },
    Exited {
        status: ExitStatus,
        reason: XWaylandExit,
    },
}

struct Authentication {
    directory: tempfile::TempDir,
}
impl Authentication {
    fn new(directory: &std::path::Path) -> io::Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("afar-xwayland-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(directory)?;
        let mut cookie = [0; 16];
        getrandom::fill(&mut cookie).map_err(io::Error::other)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.path().join("Xauthority"))?;
        // FamilyWild and an empty display field select only this private cookie.
        // XWayland's -auth reader and Xauthority consumers accept this record.
        file.write_all(&u16::MAX.to_be_bytes())?;
        for field in [&[][..], &[][..], b"MIT-MAGIC-COOKIE-1", &cookie] {
            file.write_all(&(field.len() as u16).to_be_bytes())?;
            file.write_all(field)?;
        }
        Ok(Self { directory })
    }
    fn path(&self) -> PathBuf {
        self.directory.path().join("Xauthority")
    }
}

pub(super) struct Session {
    poll: OwnedFd,
    pub(super) _pidfd: OwnedFd,
    timer: OwnedFd,
    xwm: Option<super::xwm::Runtime>,
    process: XWayland,
    client: Client,
    pub connected: bool,
    authentication: Arc<Authentication>,
    phase: XWaylandStatus,
    reason: Option<XWaylandExit>,
}
impl Session {
    fn remove_startup_sources(&self) -> io::Result<()> {
        if self.xwm.is_none() {
            epoll::delete(&self.poll, self.process.poll_fd())?;
        }
        epoll::delete(&self.poll, &self.timer)?;
        Ok(())
    }
    fn stop(&mut self, reason: XWaylandExit) -> io::Result<()> {
        if self.phase == XWaylandStatus::Stopping {
            return Ok(());
        }
        if self.phase == XWaylandStatus::Starting {
            self.remove_startup_sources()?;
        }
        self.reason = Some(reason);
        self.phase = XWaylandStatus::Stopping;
        self.process.terminate()
    }
}

pub(super) struct Integration {
    pub session: Option<Session>,
    events: VecDeque<XWaylandEvent>,
    pub update: bool,
}
impl Integration {
    pub fn new() -> Self {
        Self {
            session: None,
            events: VecDeque::new(),
            update: false,
        }
    }
    fn publish(&mut self, event: XWaylandEvent) {
        // One instance can produce at most Ready followed by Exited. Restart is
        // admitted only after the owner consumed all events of the old instance.
        self.events.push_back(event);
        self.update = true;
    }
}

pub(super) fn compositor_state(client: &Client) -> &CompositorClientState {
    if let Some(data) = client.get_data::<ClientState>() {
        &data.compositor
    } else {
        &client
            .get_data::<XWaylandClientData>()
            .expect("owned native or XWayland connection")
            .compositor_state
    }
}

impl WaylandServer {
    pub fn xwayland_status(&self) -> XWaylandStatus {
        self.xwayland
            .session
            .as_ref()
            .map_or(XWaylandStatus::Stopped, |session| session.phase)
    }
    pub fn take_xwayland_event(&mut self) -> Option<XWaylandEvent> {
        self.xwayland.events.pop_front()
    }

    /// Starts one rootless, authenticated local X server. Progress, including
    /// shutdown, is delivered by the existing Wayland source without polling timers.
    pub fn start_xwayland(&mut self, options: XWaylandOptions) -> io::Result<()> {
        if !self.accepting_clients {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wayland server has shut down",
            ));
        }
        if self.xwayland.session.is_some() || !self.xwayland.events.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "previous XWayland instance or events are still owned",
            ));
        }
        if options.startup_timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "XWayland startup timeout must be positive",
            ));
        }
        let timeout = Timespec::try_from(options.startup_timeout).map_err(io::Error::other)?;
        let authentication = Arc::new(Authentication::new(&options.runtime_directory)?);
        self.state.xwayland_shell =
            Some(smithay::wayland::xwayland_shell::XWaylandShellState::new::<
                super::State,
            >(&self.display.handle()));
        self.state.xwayland_keyboard_grab = Some(
            smithay::wayland::xwayland_keyboard_grab::XWaylandKeyboardGrabState::new::<super::State>(
                &self.display.handle(),
            ),
        );
        let mut command = Command::new(options.executable);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("XDG_RUNTIME_DIR", &options.runtime_directory)
            .args(["-nolisten", "tcp", "-auth"])
            .arg(authentication.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(options.stderr);
        let files = authentication.clone();
        let spawned = XWayland::spawn_with_command(
            &self.display.handle(),
            None,
            command,
            false,
            move |data| {
                data.insert_if_missing_threadsafe(|| files);
            },
        );
        let (mut process, client) = match spawned {
            Ok(value) => value,
            Err(error) => {
                self.remove_xwayland_globals();
                return Err(error);
            }
        };
        let scale = self.state.desired_xwayland_scale();
        compositor_state(&client).set_client_scale(scale);
        self.state.xwayland_client = Some(client.clone());
        let client_id = client.id();
        let setup = (|| -> io::Result<Session> {
            let poll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
            let pidfd = pidfd_open(
                Pid::from_raw(process.process_id() as i32).unwrap(),
                PidfdFlags::empty(),
            )?;
            let timer = timerfd_create(
                TimerfdClockId::Monotonic,
                TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
            )?;
            timerfd_settime(
                &timer,
                TimerfdTimerFlags::empty(),
                &Itimerspec {
                    it_interval: Timespec::default(),
                    it_value: timeout,
                },
            )?;
            for (fd, key) in [
                (process.poll_fd(), 1),
                (pidfd.as_fd(), 2),
                (timer.as_fd(), 3),
            ] {
                epoll::add(
                    &poll,
                    fd,
                    epoll::EventData::new_u64(key),
                    epoll::EventFlags::IN,
                )?;
            }
            let socket = process
                .take_wayland_socket()
                .expect("owned Wayland observer");
            self.transport.watch(poll.as_fd())?;
            self.transport.insert(client.id(), socket);
            Ok(Session {
                poll,
                _pidfd: pidfd,
                timer,
                process,
                client: client.clone(),
                xwm: None,
                connected: true,
                authentication,
                phase: XWaylandStatus::Starting,
                reason: None,
            })
        })();
        match setup {
            Ok(session) => self.xwayland.session = Some(session),
            Err(error) => {
                self.state.xwayland_client = None;
                self.disconnected_clients.lock().unwrap().push(client_id);
                self.retire_disconnected_clients()?;
                self.remove_xwayland_globals();
                return Err(error);
            }
        }
        Ok(())
    }

    /// Requests termination; Exited is emitted after the child is reaped and its
    /// endpoints are retired. Keep dispatching until that event to observe cleanup.
    pub fn stop_xwayland(&mut self) -> io::Result<bool> {
        let Some(session) = &mut self.xwayland.session else {
            return Ok(false);
        };
        session.stop(XWaylandExit::Requested)?;
        Ok(true)
    }

    pub(super) fn retire_xwayland_connection(&mut self) -> Option<ClientId> {
        let session = self.xwayland.session.as_mut()?;
        if session.connected && session.process.is_disconnected() {
            session.connected = false;
            Some(session.client.id())
        } else {
            None
        }
    }

    fn remove_xwayland_globals(&mut self) {
        if let Some(shell) = self.state.xwayland_shell.take() {
            self.display
                .handle()
                .remove_global::<super::State>(shell.global());
        }
        if let Some(grab) = self.state.xwayland_keyboard_grab.take() {
            self.display
                .handle()
                .remove_global::<super::State>(grab.global());
        }
    }

    pub(super) fn drive_xwayland(&mut self) -> io::Result<()> {
        let Some(mut session) = self.xwayland.session.take() else {
            return Ok(());
        };
        let result = (|| {
            let mut events = [epoll::Event {
                flags: epoll::EventFlags::empty(),
                data: epoll::EventData::new_u64(0),
            }; 4];
            let count = loop {
                match epoll::wait(&session.poll, &mut events, Some(&Timespec::default())) {
                    Err(rustix::io::Errno::INTR) => continue,
                    value => break value?,
                }
            };
            if events[..count].iter().any(|event| event.data.u64() == 2) {
                let status = session
                    .process
                    .try_wait()?
                    .expect("pidfd readiness denotes process exit");
                let reason = session.reason.take().unwrap_or_else(|| {
                    if session.phase == XWaylandStatus::Starting {
                        XWaylandExit::StartupFailed("XWayland exited before readiness".into())
                    } else {
                        XWaylandExit::Unexpected
                    }
                });
                return Ok(Some((status, reason)));
            }
            if session.phase == XWaylandStatus::Starting {
                if events[..count].iter().any(|event| event.data.u64() == 3) {
                    session.stop(XWaylandExit::StartupTimeout)?;
                } else if events[..count].iter().any(|event| event.data.u64() == 1) {
                    match session.process.take_socket() {
                        Ok(Some(xwm_connection)) => {
                            let runtime =
                                super::xwm::Runtime::new(xwm_connection, session.client.clone())?;
                            epoll::add(
                                &session.poll,
                                runtime.event_loop.as_fd(),
                                epoll::EventData::new_u64(4),
                                epoll::EventFlags::IN,
                            )?;
                            epoll::delete(&session.poll, session.process.poll_fd())?;
                            session.xwm = Some(runtime);
                        }
                        Ok(None) => (),
                        Err(error) => {
                            session.stop(XWaylandExit::StartupFailed(error.to_string()))?
                        }
                    }
                }
            }
            if session.phase != XWaylandStatus::Stopping
                && let Some(runtime) = session.xwm.as_mut()
            {
                match runtime.dispatch(&mut self.state, &self.display.handle()) {
                    Ok(true) => {
                        session.remove_startup_sources()?;
                        session.phase = XWaylandStatus::Ready;
                        self.xwayland.publish(XWaylandEvent::Ready {
                            display: format!(":{}", session.process.display_number()),
                            xauthority: session.authentication.path(),
                        });
                    }
                    Ok(false) => (),
                    Err(error) => {
                        session.stop(XWaylandExit::WindowManagerFailed(error.to_string()))?
                    }
                }
            }
            if let Some(error) = self.state.xwm_error.take() {
                session.stop(XWaylandExit::WindowManagerFailed(error))?;
            }
            if !session.connected {
                session.stop(XWaylandExit::ConnectionClosed)?;
            }
            Ok(None)
        })();
        match result {
            Ok(Some((status, reason))) => {
                self.transport.unwatch(session.poll.as_fd())?;
                self.display
                    .handle()
                    .backend_handle()
                    .kill_client(session.client.id(), DisconnectReason::ConnectionClosed);
                self.disconnected_clients
                    .lock()
                    .unwrap()
                    .push(session.client.id());
                // Tear down protocol sources before releasing the XWM record.
                session.xwm.take();
                let surfaces: Vec<_> = self
                    .state
                    .windows
                    .values()
                    .filter(|window| window.x11().is_some())
                    .map(|window| window.id.surface.clone())
                    .collect();
                for surface in surfaces {
                    self.state.remove_window(&surface);
                }
                self.state.xwayland_client = None;
                self.state.xwm.take();
                self.state.clear_x11_selection(
                    None,
                    smithay::wayland::selection::SelectionTarget::Clipboard,
                );
                self.state.clear_x11_selection(
                    None,
                    smithay::wayland::selection::SelectionTarget::Primary,
                );
                self.state.x11_ids.clear();
                self.state.x11_override_redirect.clear();
                self.state.x11_override_redirect_order.clear();
                self.state.output_update = true;
                self.state.xwm_setup.take();
                self.state.xwm_error.take();
                drop(session);
                self.retire_disconnected_clients()?;
                self.remove_xwayland_globals();
                self.xwayland
                    .publish(XWaylandEvent::Exited { status, reason });
                Ok(())
            }
            other => {
                self.xwayland.session = Some(session);
                other.map(|_| ())
            }
        }
    }
}
