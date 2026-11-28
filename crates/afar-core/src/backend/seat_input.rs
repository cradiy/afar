use std::{
    cell::RefCell,
    collections::HashMap,
    fmt, io,
    os::fd::{AsFd, AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use rustix::{
    fs::{OFlags, fcntl_setfl},
    io::Errno,
};
use smithay::{
    backend::{
        input::InputEvent,
        libinput::LibinputInputBackend,
        session::{AsErrno, Event as SeatEvent},
    },
    input::keyboard::LedState,
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        input::{self, Libinput, LibinputInterface, event::EventTrait},
    },
    utils::DeviceFd,
};

use super::{SeatError, SeatSession};

mod configuration;
pub use configuration::{
    AccelSpeed, AccelerationProfile, ClickMethod, DeviceParameters, InputConfiguration,
    ScrollFactor,
};
pub(crate) use configuration::is_touchpad_device;

#[derive(Default)]
pub struct SeatInputState {
    pub leds: LedState,
    pub configuration: Arc<InputConfiguration>,
}

#[derive(Debug)]
pub struct SeatInputOpenError {
    pub path: PathBuf,
    pub error: SeatError,
}

impl fmt::Display for SeatInputOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot open input device {}: {}",
            self.path.display(),
            self.error
        )
    }
}

impl std::error::Error for SeatInputOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug)]
pub enum SeatInputEvent {
    Input(InputEvent<LibinputInputBackend>),
    OpenFailed(SeatInputOpenError),
}

#[derive(Debug)]
pub enum SeatInputError {
    Inactive,
    AssignSeat(String),
    Resume(String),
}

impl fmt::Display for SeatInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inactive => f.write_str("input seat has no active authorization"),
            Self::AssignSeat(seat) => write!(f, "libinput cannot assign seat {seat}"),
            Self::Resume(seat) => write!(f, "libinput cannot resume seat {seat}"),
        }
    }
}

impl std::error::Error for SeatInputError {}

struct Interface {
    seat: SeatSession,
    leases: HashMap<RawFd, DeviceFd>,
    errors: Rc<RefCell<Vec<SeatInputOpenError>>>,
}

impl Interface {
    fn open(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, SeatError> {
        let lease = self.seat.open_device(path)?;
        fcntl_setfl(&lease, OFlags::from_bits_retain(flags as u32))
            .map_err(|error| SeatError::Io(error.into()))?;
        let fd = lease.as_fd().try_clone_to_owned().map_err(SeatError::Io)?;
        self.leases.insert(fd.as_raw_fd(), lease);
        Ok(fd)
    }
}

impl LibinputInterface for Interface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        self.open(path, flags).map_err(|error| {
            let errno = match &error {
                SeatError::Inactive => Errno::ACCESS.raw_os_error(),
                SeatError::Closed => Errno::NODEV.raw_os_error(),
                SeatError::Session(error) => {
                    error.as_errno().unwrap_or(Errno::NODEV.raw_os_error())
                }
                SeatError::Io(error) => error.raw_os_error().unwrap_or(Errno::IO.raw_os_error()),
            };
            self.errors.borrow_mut().push(SeatInputOpenError {
                path: path.to_path_buf(),
                error,
            });
            -errno
        })
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        let lease = self
            .leases
            .remove(&fd.as_raw_fd())
            .expect("libinput closes an owned input descriptor");
        drop(fd);
        drop(lease);
    }
}

#[derive(PartialEq, Eq)]
enum Activity {
    Active,
    Suspended,
    Closed,
}

struct Keyboard {
    device: input::Device,
    applied: Option<input::Led>,
}

/// A seat-authorized udev input context. The owner cancels Wayland input first,
/// then calls seat_event synchronously before SeatSource acknowledges disable.
/// Suspension closes evdev descriptors even if consumers retain device events.
/// Event metadata returns hardware indicators and device configuration from routing.
pub struct SeatInputSource {
    backend: LibinputInputBackend,
    seat: SeatSession,
    activity: Activity,
    errors: Rc<RefCell<Vec<SeatInputOpenError>>>,
    removed: Vec<input::Device>,
    control: Option<Token>,
    keyboards: Vec<Keyboard>,
    state: SeatInputState,
    configuration: Arc<InputConfiguration>,
    pointers: Vec<configuration::Pointer>,
}

impl SeatInputSource {
    pub fn new(seat: &SeatSession) -> Result<Self, SeatInputError> {
        if !seat.is_active() {
            return Err(SeatInputError::Inactive);
        }
        let errors = Rc::new(RefCell::new(Vec::new()));
        let interface = Interface {
            seat: seat.clone(),
            leases: HashMap::new(),
            errors: errors.clone(),
        };
        let mut context = Libinput::new_with_udev(interface);
        let name = seat.seat();
        context
            .udev_assign_seat(&name)
            .map_err(|()| SeatInputError::AssignSeat(name))?;
        Ok(Self {
            backend: LibinputInputBackend::new(context),
            seat: seat.clone(),
            activity: Activity::Active,
            errors,
            removed: Vec::new(),
            control: None,
            keyboards: Vec::new(),
            state: SeatInputState::default(),
            configuration: Arc::default(),
            pointers: Vec::new(),
        })
    }

    /// Set the desired physical indicators outside input dispatch. Inactive
    /// contexts retain them for devices admitted after the seat resumes.
    /// During dispatch, update the event's SeatInputState metadata instead.
    pub fn set_led_state(&mut self, leds: LedState) {
        self.state.leds = leds;
        self.sync_leds();
    }

    pub fn set_configuration(&mut self, configuration: Arc<InputConfiguration>) {
        self.state.configuration = configuration;
        self.sync_configuration();
    }

    fn sync_configuration(&mut self) {
        configuration::synchronize(
            &mut self.configuration,
            &self.state.configuration,
            &mut self.pointers,
        );
    }

    fn sync_leds(&mut self) {
        if self.activity != Activity::Active {
            return;
        }
        let leds = self.state.leds.into();
        for keyboard in &mut self.keyboards {
            if keyboard.applied != Some(leds) {
                keyboard.device.led_update(leds);
                keyboard.applied = Some(leds);
            }
        }
    }

    fn suspend_context(&mut self) {
        self.keyboards.clear();
        self.pointers.clear();
        let mut context = self.backend.context().clone();
        context.suspend();
        // Old input must not leak through an immediate pause/resume. Keep only
        // lifecycle removals, delivered before any new devices or input.
        for event in &mut context {
            if let input::Event::Device(input::event::DeviceEvent::Removed(event)) = event {
                self.removed.push(event.device());
            }
        }
    }

    pub fn seat_event(&mut self, event: SeatEvent) -> Result<(), SeatInputError> {
        if self.activity == Activity::Closed {
            return Ok(());
        }
        match event {
            SeatEvent::PauseSession if self.activity == Activity::Active => {
                self.activity = Activity::Suspended;
                self.suspend_context();
            }
            SeatEvent::ActivateSession if self.activity == Activity::Suspended => {
                if !self.seat.is_active() {
                    return Err(SeatInputError::Inactive);
                }
                if self.backend.context().clone().resume().is_err() {
                    self.suspend_context();
                    return Err(SeatInputError::Resume(self.seat.seat()));
                }
                self.activity = Activity::Active;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn close(&mut self) {
        if self.activity != Activity::Closed {
            self.activity = Activity::Closed;
            self.suspend_context();
        }
    }
}

impl Drop for SeatInputSource {
    fn drop(&mut self) {
        self.close();
    }
}

impl EventSource for SeatInputSource {
    type Event = SeatInputEvent;
    type Metadata = SeatInputState;
    type Ret = ();
    type Error = io::Error;
    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        if !self.removed.is_empty() || !self.errors.borrow().is_empty() {
            return Ok(self.control.map(|token| (Readiness::EMPTY, token)));
        }
        self.backend.before_sleep()
    }

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(SeatInputEvent, &mut SeatInputState),
    {
        for device in self.removed.drain(..) {
            callback(
                SeatInputEvent::Input(InputEvent::DeviceRemoved { device }),
                &mut self.state,
            );
        }
        for error in self.errors.borrow_mut().drain(..) {
            callback(SeatInputEvent::OpenFailed(error), &mut self.state);
        }
        self.sync_configuration();
        if Some(token) == self.control {
            self.sync_leds();
            return Ok(PostAction::Continue);
        }
        let active = self.activity == Activity::Active;
        let keyboards = &mut self.keyboards;
        let state = &mut self.state;
        let configuration = &mut self.configuration;
        let pointers = &mut self.pointers;
        match self.backend.process_events(readiness, token, |event, _| {
            match &event {
                InputEvent::DeviceAdded { device } if active => {
                    if let Some(pointer) = configuration::Pointer::new(device, configuration) {
                        pointers.push(pointer);
                    }
                    if device.has_capability(input::DeviceCapability::Keyboard) {
                        keyboards.push(Keyboard {
                            device: device.clone(),
                            applied: None,
                        });
                    }
                }
                InputEvent::DeviceRemoved { device } => {
                    keyboards.retain(|keyboard| &keyboard.device != device);
                    pointers.retain(|pointer| !pointer.matches(device));
                }
                _ => (),
            }
            if active || matches!(event, InputEvent::DeviceRemoved { .. }) {
                callback(SeatInputEvent::Input(event), state);
                configuration::synchronize(configuration, &state.configuration, pointers);
            }
        }) {
            Ok(action) => {
                self.sync_leds();
                Ok(action)
            }
            Err(error) => {
                self.close();
                Err(error)
            }
        }
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.backend.register(poll, factory)?;
        self.control = Some(factory.token());
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.backend.reregister(poll, factory)?;
        self.control = Some(factory.token());
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.control = None;
        self.backend.unregister(poll)
    }
}
