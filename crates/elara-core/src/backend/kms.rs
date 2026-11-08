use std::{
    collections::HashMap,
    fmt,
    hash::{Hash, Hasher},
    io,
    rc::Rc,
};

use smithay::{
    backend::drm::{
        CreateDrmNodeError, DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmError, DrmEvent,
        DrmEventMetadata, DrmNode, DrmSurface, NodeType, PlaneConfig, PlaneState,
    },
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        drm::control::{Mode, connector, crtc, framebuffer},
    },
    utils::{DeviceFd, Rectangle, Transform},
};

use super::{CrtcPlan, DrmOutputSnapshot, DrmProbe};

#[derive(Debug)]
pub enum KmsError {
    Node(CreateDrmNodeError),
    DeviceInstance,
    Master(io::Error),
    Drm(DrmError),
    Inactive,
    InvalidPlan(connector::Handle),
    ModeUnavailable(connector::Handle),
    OutputInUse {
        connector: connector::Handle,
        crtc: crtc::Handle,
    },
    UnknownOutput,
}

impl fmt::Display for KmsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(error) => write!(f, "invalid KMS device: {error}"),
            Self::DeviceInstance => {
                f.write_str("KMS device, snapshot and plan must belong to the same device instance")
            }
            Self::Master(error) => write!(f, "failed to acquire DRM master: {error}"),
            Self::Drm(error) => write!(f, "KMS operation failed: {error}"),
            Self::Inactive => f.write_str("KMS device is inactive"),
            Self::InvalidPlan(connector) => {
                write!(f, "no compatible planned CRTC for {connector:?}")
            }
            Self::ModeUnavailable(connector) => write!(f, "mode is unavailable for {connector:?}"),
            Self::OutputInUse { connector, crtc } => write!(
                f,
                "connector {connector:?} or CRTC {crtc:?} is already managed"
            ),
            Self::UnknownOutput => f.write_str("output is no longer managed by this KMS device"),
        }
    }
}

impl std::error::Error for KmsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Node(error) => Some(error),
            Self::Master(error) => Some(error),
            Self::Drm(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct OutputIdentity {
    connector: connector::Handle,
    crtc: crtc::Handle,
}

/// An output instance, not a reusable connector or CRTC number.
#[derive(Debug, Clone)]
pub struct KmsOutputId(Rc<OutputIdentity>);

impl PartialEq for KmsOutputId {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for KmsOutputId {}
impl Hash for KmsOutputId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.0).hash(state);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct KmsOutputInfo {
    pub connector: connector::Handle,
    pub crtc: crtc::Handle,
    /// Requested mode. Creation and TEST_ONLY do not establish presentation.
    pub pending_mode: Mode,
}

/// Owns every surface on one atomic device. Surface destruction precedes device
/// restoration and master release; callers cannot retain a surface past its
/// event source or bypass its instance/activation checks.
#[derive(Debug)]
pub struct KmsDevice {
    outputs: HashMap<KmsOutputId, DrmSurface>,
    drm: DrmDevice,
    probe: DrmProbe,
}

impl KmsDevice {
    pub fn is_active(&self) -> bool {
        self.drm.is_active()
    }

    pub fn pause(&mut self) {
        if self.drm.is_active() {
            self.drm.pause();
        }
    }

    /// Reacquire the device and reset its planes before restoring outputs.
    /// A failed activation never leaves this owner active.
    pub fn activate(&mut self) -> Result<(), KmsError> {
        if let Err(error) = self.drm.activate(true) {
            if self.drm.is_active() {
                self.drm.pause();
            }
            return Err(KmsError::Drm(error));
        }
        Ok(())
    }

    pub fn create_output(
        &mut self,
        snapshot: &DrmOutputSnapshot,
        plan: &CrtcPlan,
        connector: connector::Handle,
        mode: Mode,
    ) -> Result<KmsOutputId, KmsError> {
        self.active()?;
        if snapshot.probe() != &self.probe || plan.probe() != &self.probe {
            return Err(KmsError::DeviceInstance);
        }
        let info = snapshot
            .connectors()
            .iter()
            .find(|info| info.handle == connector)
            .ok_or(KmsError::InvalidPlan(connector))?;
        let assignment = plan
            .assignments()
            .iter()
            .find(|assignment| assignment.connector == connector)
            .filter(|assignment| info.possible_crtcs.contains(&assignment.crtc))
            .ok_or(KmsError::InvalidPlan(connector))?;
        if info.state != connector::State::Connected || !info.modes.contains(&mode) {
            return Err(KmsError::ModeUnavailable(connector));
        }
        if self
            .outputs
            .keys()
            .any(|id| id.0.connector == connector || id.0.crtc == assignment.crtc)
        {
            return Err(KmsError::OutputInUse {
                connector,
                crtc: assignment.crtc,
            });
        }
        let surface = self
            .drm
            .create_surface(assignment.crtc, mode, &[connector])
            .map_err(KmsError::Drm)?;
        let id = KmsOutputId(Rc::new(OutputIdentity {
            connector,
            crtc: assignment.crtc,
        }));
        self.outputs.insert(id.clone(), surface);
        Ok(id)
    }

    pub fn output(&self, id: &KmsOutputId) -> Option<KmsOutputInfo> {
        self.outputs.get(id).map(|surface| KmsOutputInfo {
            connector: id.0.connector,
            crtc: surface.crtc(),
            pending_mode: surface.pending_mode(),
        })
    }

    /// Validate a complete primary-plane framebuffer with atomic TEST_ONLY.
    /// This does not submit the frame or update presentation state.
    pub fn test_output(&self, id: &KmsOutputId, fb: framebuffer::Handle) -> Result<(), KmsError> {
        self.active()?;
        let surface = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        let (width, height) = surface.pending_mode().size();
        surface
            .test_state(
                [PlaneState {
                    handle: surface.plane(),
                    config: Some(PlaneConfig {
                        src: Rectangle::from_size((f64::from(width), f64::from(height)).into()),
                        dst: Rectangle::from_size((i32::from(width), i32::from(height)).into()),
                        transform: Transform::Normal,
                        alpha: 1.,
                        damage_clips: None,
                        fb,
                        fence: None,
                    }),
                }],
                true,
            )
            .map_err(KmsError::Drm)
    }

    pub fn remove_output(&mut self, id: &KmsOutputId) -> Result<(), KmsError> {
        let surface = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        if self.drm.is_active() {
            surface.clear().map_err(KmsError::Drm)?;
        }
        self.outputs.remove(id);
        Ok(())
    }

    fn active(&self) -> Result<(), KmsError> {
        if self.drm.is_active() {
            Ok(())
        } else {
            Err(KmsError::Inactive)
        }
    }
}

#[derive(Debug)]
pub struct KmsEvent {
    pub event: DrmEvent,
    pub metadata: Option<DrmEventMetadata>,
}

/// Opening this source acquires DRM master and resets the owned device. The
/// caller owns device access, normally through an active seat lease, and must
/// register the source before submitting frames. It must never be opened over
/// another live desktop.
#[derive(Debug)]
pub struct KmsSource {
    device: KmsDevice,
    notifier: DrmDeviceNotifier,
}

impl KmsSource {
    pub fn new(fd: DeviceFd, probe: DrmProbe) -> Result<Self, KmsError> {
        let node = DrmNode::from_file(&fd).map_err(KmsError::Node)?;
        if node.ty() != NodeType::Primary || node != probe.node() {
            return Err(KmsError::DeviceInstance);
        }
        let fd = DrmDeviceFd::new_master(fd).map_err(KmsError::Master)?;
        let (drm, notifier) = DrmDevice::new_atomic(fd, true).map_err(KmsError::Drm)?;
        Ok(Self {
            device: KmsDevice {
                outputs: HashMap::new(),
                drm,
                probe,
            },
            notifier,
        })
    }

    pub fn device(&self) -> &KmsDevice {
        &self.device
    }
    pub fn device_mut(&mut self) -> &mut KmsDevice {
        &mut self.device
    }
}

impl EventSource for KmsSource {
    type Event = KmsEvent;
    type Metadata = KmsDevice;
    type Ret = ();
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, io::Error>
    where
        F: FnMut(KmsEvent, &mut KmsDevice),
    {
        self.notifier
            .process_events(readiness, token, |event, metadata| {
                callback(
                    KmsEvent {
                        event,
                        metadata: *metadata,
                    },
                    &mut self.device,
                );
            })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.notifier.unregister(poll)
    }
}
