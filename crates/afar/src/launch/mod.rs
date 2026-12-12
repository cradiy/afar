use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::{CString, OsStr, OsString},
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use afar_control::{Failure, Responder};
use afar_core::{
    backend::{GpuMode, PRIME_OFFLOAD_ENV_KEYS},
    wayland::OperationOutcome,
};
use calloop::{
    EventSource, Interest, LoopHandle, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
    channel::{self, Channel},
    generic::Generic,
};
use nix::{
    spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawnp},
    sys::signal::{SigSet, Signal as NixSignal},
};
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitOptions, kill_process_group, pidfd_open, waitpid,
};

pub(crate) const REQUEST_LIMIT: usize = 8;

/// Per-launch GPU routing override for `app.spawn`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchGpu {
    #[default]
    Auto,
    Integrated,
    Discrete,
}

/// Active GPU offload environment policy applied to launched desktop apps.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct GpuLaunchPolicy {
    pub mode: GpuMode,
    pub offload: Vec<String>,
    pub discrete_env: Vec<(String, String)>,
}

#[derive(Clone)]
struct Environment {
    wayland: PathBuf,
    control: Option<PathBuf>,
    xwayland: Option<(String, PathBuf)>,
    gpu_policy: GpuLaunchPolicy,
}

struct Work {
    id: u64,
    argv: Arc<[String]>,
    gpu: LaunchGpu,
    environment: Arc<Environment>,
}

pub(crate) struct Spawned {
    pid: Pid,
    exit: OwnedFd,
}

struct Completed {
    id: u64,
    result: io::Result<Spawned>,
}

pub(crate) struct Completion {
    result: io::Result<Spawned>,
    responder: Option<Responder>,
}

/// One spawn worker; child exit readiness is owned by the session event loop.
/// Child signal state is set by posix_spawn without changing worker signal state.
pub(crate) struct Launcher {
    environment: Arc<Environment>,
    requests: mpsc::Sender<Work>,
    results: Channel<Completed>,
    pending: HashMap<u64, Option<Responder>>,
    next: u64,
    startup: VecDeque<Arc<[String]>>,
    session_ready: bool,
    waiting_for_xwayland: bool,
    stopping: Arc<AtomicBool>,
    // Detaching on shutdown keeps a slow exec off the compositor's exit path.
    // A child returned after its receiver closes is reaped by this worker.
    _worker: JoinHandle<()>,
}

impl Launcher {
    pub fn new(wayland: PathBuf, control: PathBuf) -> io::Result<Self> {
        let (requests, work) = mpsc::channel::<Work>();
        let (sender, results) = channel::sync_channel(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = stopping.clone();
        let worker = thread::Builder::new()
            .name("afar-launch".into())
            .spawn(move || {
                while let Ok(work) = work.recv() {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let result = spawn(&work.environment, &work.argv, work.gpu).map_err(|error| {
                        io::Error::new(error.kind(), format!("start {:?}: {error}", work.argv[0]))
                    });
                    if let Err(error) = sender.send(Completed {
                        id: work.id,
                        result,
                    }) {
                        if let Ok(process) = error.0.result
                            && let Err(error) = waitpid(Some(process.pid), WaitOptions::empty())
                        {
                            log::error!("Reap application after session shutdown: {error}");
                        }
                        break;
                    }
                }
            })?;
        Ok(Self {
            environment: Arc::new(Environment {
                wayland,
                control: Some(control),
                xwayland: None,
                gpu_policy: GpuLaunchPolicy::default(),
            }),
            requests,
            results,
            pending: HashMap::new(),
            next: 0,
            startup: VecDeque::new(),
            session_ready: false,
            waiting_for_xwayland: false,
            stopping,
            _worker: worker,
        })
    }

    pub fn startup(&mut self, programs: Vec<Arc<[String]>>, wait_for_xwayland: bool) {
        self.startup = programs.into();
        self.waiting_for_xwayland = wait_for_xwayland;
    }

    pub fn ready(&mut self) -> io::Result<()> {
        self.session_ready = true;
        self.pump_startup()
    }

    pub fn set_xwayland(&mut self, value: Option<(String, PathBuf)>) -> io::Result<()> {
        Arc::make_mut(&mut self.environment).xwayland = value;
        self.waiting_for_xwayland = false;
        self.pump_startup()
    }

    pub fn set_gpu_policy(&mut self, policy: GpuLaunchPolicy) {
        Arc::make_mut(&mut self.environment).gpu_policy = policy;
    }

    fn pump_startup(&mut self) -> io::Result<()> {
        if self.session_ready && !self.waiting_for_xwayland {
            while self.pending.len() < REQUEST_LIMIT {
                let Some(argv) = self.startup.pop_front() else {
                    break;
                };
                self.queue(argv)
                    .map_err(|error| io::Error::other(error.message))?;
            }
        }
        Ok(())
    }

    fn queue(&mut self, argv: Arc<[String]>) -> Result<u64, Failure> {
        self.queue_with_environment(self.environment.clone(), argv, LaunchGpu::Auto)
    }

    fn queue_with_environment(
        &mut self,
        environment: Arc<Environment>,
        argv: Arc<[String]>,
        gpu: LaunchGpu,
    ) -> Result<u64, Failure> {
        if self.pending.len() >= REQUEST_LIMIT {
            return Err(Failure::new(
                "resource_limit",
                "Application launch queue is full",
            ));
        }
        let id = self
            .next
            .checked_add(1)
            .expect("application launch IDs exhausted");
        self.requests
            .send(Work {
                id,
                argv,
                gpu,
                environment,
            })
            .map_err(|_| Failure::new("internal_error", "Application launch worker stopped"))?;
        self.next = id;
        self.pending.insert(id, None);
        Ok(id)
    }

    pub fn request(&mut self, argv: Arc<[String]>, responder: Option<Responder>) -> io::Result<()> {
        self.request_with_gpu(argv, LaunchGpu::Auto, responder)
    }

    pub fn request_with_gpu(
        &mut self,
        argv: Arc<[String]>,
        gpu: LaunchGpu,
        responder: Option<Responder>,
    ) -> io::Result<()> {
        self.send_request(self.environment.clone(), argv, gpu, responder)
    }

    pub fn request_isolated(
        &mut self,
        wayland: PathBuf,
        argv: Arc<[String]>,
        responder: Option<Responder>,
    ) -> io::Result<()> {
        let environment = Arc::new(Environment {
            wayland,
            control: None,
            xwayland: None,
            gpu_policy: GpuLaunchPolicy::default(),
        });
        self.send_request(environment, argv, LaunchGpu::Auto, responder)
    }

    fn send_request(
        &mut self,
        environment: Arc<Environment>,
        argv: Arc<[String]>,
        gpu: LaunchGpu,
        responder: Option<Responder>,
    ) -> io::Result<()> {
        match self.queue_with_environment(environment, argv, gpu) {
            Ok(id) => {
                *self.pending.get_mut(&id).unwrap() = responder;
                Ok(())
            }
            Err(error) => {
                log::warn!("Application launch rejected: {error:?}");
                if let Some(responder) = responder {
                    responder.respond(Err(error))
                } else {
                    Ok(())
                }
            }
        }
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
    }
}

fn apply_gpu_environment(
    variables: &mut BTreeMap<OsString, OsString>,
    policy: &GpuLaunchPolicy,
    gpu: LaunchGpu,
    argv0: &str,
) {
    let matches_offload = || {
        let basename = Path::new(argv0)
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(argv0);
        policy.offload.iter().any(|pattern| {
            afar_core::wayland::glob_match(pattern, argv0)
                || afar_core::wayland::glob_match(pattern, basename)
        })
    };
    let use_discrete = match gpu {
        LaunchGpu::Discrete => true,
        LaunchGpu::Integrated => false,
        LaunchGpu::Auto => match policy.mode {
            GpuMode::Integrated => false,
            GpuMode::Discrete => true,
            GpuMode::Hybrid => matches_offload(),
        },
    };
    let force_clear =
        gpu == LaunchGpu::Integrated || (gpu == LaunchGpu::Auto && policy.mode == GpuMode::Integrated);
    if force_clear {
        for key in PRIME_OFFLOAD_ENV_KEYS {
            variables.remove(OsStr::new(key));
        }
    } else if use_discrete {
        for (name, value) in &policy.discrete_env {
            variables.insert(name.into(), value.into());
        }
    }
}

fn spawn(environment: &Environment, argv: &[String], gpu: LaunchGpu) -> io::Result<Spawned> {
    let mut variables: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for name in [
        "WAYLAND_SOCKET",
        "DISPLAY",
        "XAUTHORITY",
        "AFAR_CONTROL_SOCKET",
    ] {
        variables.remove(std::ffi::OsStr::new(name));
    }
    for (name, value) in [
        ("WAYLAND_DISPLAY", environment.wayland.as_os_str()),
        ("XDG_SESSION_TYPE", std::ffi::OsStr::new("wayland")),
        ("XDG_CURRENT_DESKTOP", std::ffi::OsStr::new("Afar")),
        ("XDG_SESSION_DESKTOP", std::ffi::OsStr::new("afar")),
    ] {
        variables.insert(name.into(), value.into());
    }
    if let Some(control) = &environment.control {
        variables.insert("AFAR_CONTROL_SOCKET".into(), control.as_os_str().into());
    }
    if let Some((display, authority)) = &environment.xwayland {
        variables.insert("DISPLAY".into(), display.into());
        variables.insert("XAUTHORITY".into(), authority.as_os_str().into());
    }
    if let Some(program) = argv.first() {
        apply_gpu_environment(&mut variables, &environment.gpu_policy, gpu, program);
    }
    let variables = encode_environment(variables);
    let argv: Vec<_> = argv
        .iter()
        .map(|value| CString::new(value.as_bytes()).expect("spawn arguments are validated"))
        .collect();
    let pid = spawn_detached(&argv, &variables)?;
    match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(exit) => Ok(Spawned { pid, exit }),
        Err(error) => {
            // The new process cannot be handed to the session without its exit watch.
            match kill_process_group(pid, Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                Err(error) => return Err(error.into()),
            }
            waitpid(Some(pid), WaitOptions::empty())?;
            Err(error.into())
        }
    }
}

fn encode_environment(variables: BTreeMap<OsString, OsString>) -> Vec<CString> {
    variables
        .into_iter()
        .map(|(name, value)| {
            let mut entry = name.into_vec();
            entry.push(b'=');
            entry.extend(value.into_vec());
            CString::new(entry).expect("OS environment cannot contain NUL")
        })
        .collect()
}

fn spawn_detached(argv: &[CString], variables: &[CString]) -> io::Result<Pid> {
    let mut attributes = PosixSpawnAttr::init()?;
    attributes.set_sigmask(&SigSet::empty())?;
    let mut defaults = SigSet::empty();
    for signal in [
        NixSignal::SIGINT,
        NixSignal::SIGTERM,
        NixSignal::SIGHUP,
        NixSignal::SIGQUIT,
        NixSignal::SIGPIPE,
    ] {
        defaults.add(signal);
    }
    attributes.set_sigdefault(&defaults)?;
    // POSIX_SPAWN_SETSID starts both a new session and a new process group (SID = PGID = PID).
    // Combining it with POSIX_SPAWN_SETPGROUP would fail with EPERM on the session leader.
    attributes.set_flags(
        PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK
            | PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF
            | PosixSpawnFlags::from_bits_retain(nix::libc::POSIX_SPAWN_SETSID as _),
    )?;
    let stdin_null = rustix::fs::open(
        "/dev/null",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let output_null = rustix::fs::open(
        "/dev/null",
        rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let mut files = PosixSpawnFileActions::init()?;
    files.add_dup2(stdin_null.as_raw_fd(), 0)?;
    files.add_dup2(output_null.as_raw_fd(), 1)?;
    files.add_dup2(output_null.as_raw_fd(), 2)?;
    let pid = posix_spawnp(&argv[0], &files, &attributes, argv, variables)?;
    Ok(Pid::from_raw(pid.as_raw()).expect("spawn returns a child PID"))
}

/// Spawn `program` with the current environment in a new session detached from any TTY.
pub(crate) fn spawn_detached_current_env(program: &OsStr, args: &[&OsStr]) -> io::Result<Pid> {
    let mut argv = Vec::with_capacity(1 + args.len());
    argv.push(
        CString::new(program.as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
    );
    for arg in args {
        argv.push(
            CString::new(arg.as_bytes())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
        );
    }
    let variables = encode_environment(std::env::vars_os().collect());
    spawn_detached(&argv, &variables)
}

pub(crate) fn complete<S: 'static>(
    handle: &LoopHandle<'static, S>,
    event: Completion,
    observations: &crate::control::Observations,
) -> io::Result<()> {
    let result = match event.result {
        Ok(Spawned { pid, exit }) => {
            handle
                .insert_source(
                    Generic::new(exit, Interest::READ, Mode::Level),
                    move |_, _, _| {
                        let status = waitpid(Some(pid), WaitOptions::empty())?
                            .expect("readable child pidfd has an exit status");
                        log::info!("Application exited pid={pid:?} status={status:?}");
                        Ok(PostAction::Remove)
                    },
                )
                .map_err(|error| error.error)?;
            log::info!("Application started pid={pid:?}");
            Ok(OperationOutcome::Accepted)
        }
        Err(error) => {
            log::warn!("Application launch failed: {error}");
            Err(Failure::new("launch_failed", error.to_string()))
        }
    };
    if let Some(responder) = event.responder {
        responder.respond(observations.finish(result))?;
    }
    Ok(())
}

impl EventSource for Launcher {
    type Event = Completion;
    type Metadata = ();
    type Ret = io::Result<()>;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let pending = &mut self.pending;
        let mut error = None;
        let action = self
            .results
            .process_events(readiness, token, |event, _| match event {
                channel::Event::Msg(done) => {
                    let responder = pending
                        .remove(&done.id)
                        .expect("completion belongs to a pending launch");
                    if let Err(failure) = callback(
                        Completion {
                            result: done.result,
                            responder,
                        },
                        &mut (),
                    ) {
                        error.get_or_insert(failure);
                    }
                }
                channel::Event::Closed => {
                    error.get_or_insert_with(|| {
                        io::Error::other("application launch worker stopped")
                    });
                }
            })
            .map_err(io::Error::other)?;
        if let Some(error) = error {
            return Err(error);
        }
        self.pump_startup()?;
        Ok(action)
    }
    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.results.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.results.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.results.unregister(poll)
    }
}

#[cfg(test)]
mod tests;
