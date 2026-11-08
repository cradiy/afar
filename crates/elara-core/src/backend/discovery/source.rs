use std::{
    io,
    marker::PhantomData,
    rc::Rc,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
};

use smithay::{
    backend::drm::{DrmNode, NodeType},
    reexports::calloop::{
        self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
        ping::{Ping, PingSource, make_ping},
    },
    utils::DeviceFd,
};

use super::{
    DrmConnector, DrmConnectorChange, DrmOutputError, DrmOutputSnapshot, QueryDevice, replace, scan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrmProbeKind {
    Cached,
    /// Request a fresh status, EDID and mode probe. Only the current DRM master
    /// can force it; use after activation or a hotplug event, never each frame.
    Refresh,
}

#[derive(Debug)]
struct Requests {
    pending: Option<DrmProbeKind>,
    stopping: bool,
}

#[derive(Debug)]
struct SharedRequests {
    state: Mutex<Requests>,
    ready: Condvar,
}

/// At most one pending request is retained while a scan runs. A cached request
/// cannot replace a queued refresh. Stopping cancels pending and returned work;
/// an in-flight kernel ioctl retains its device lease until it finishes.
#[derive(Debug, Clone)]
pub struct DrmProbe {
    node: DrmNode,
    shared: Arc<SharedRequests>,
    // Requests and cancellation are serialized with owner-side dispatch.
    _owner: PhantomData<Rc<()>>,
}

impl PartialEq for DrmProbe {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

impl Eq for DrmProbe {}

impl DrmProbe {
    pub fn node(&self) -> DrmNode {
        self.node
    }

    pub fn request(&self, kind: DrmProbeKind) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        if state.stopping {
            return false;
        }
        if state.pending != Some(DrmProbeKind::Refresh) {
            state.pending = Some(kind);
        }
        self.shared.ready.notify_one();
        true
    }

    pub fn stop(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.stopping = true;
        state.pending = None;
        self.shared.ready.notify_one();
    }

    fn stopping(&self) -> bool {
        self.shared.state.lock().unwrap().stopping
    }
}

#[derive(Debug)]
pub enum DrmOutputEvent {
    Updated(Vec<DrmConnectorChange>),
    Failed(DrmOutputError),
    /// The worker has released its device reference. Other rendering or output
    /// resources may still hold the shared seat lease.
    Stopped,
}

type ScanResult = Result<Vec<DrmConnector>, DrmOutputError>;

/// Connector IO runs on one worker, with one pending request and one queued
/// result. Only dispatch applies snapshots. Dropping the source cancels work
/// without blocking the owner; Stopped permits an orderly seat teardown.
#[derive(Debug)]
pub struct DrmOutputSource {
    probe: DrmProbe,
    results: mpsc::Receiver<ScanResult>,
    wake: PingSource,
    ping: Ping,
    snapshot: DrmOutputSnapshot,
}

struct WakeOnDrop(Ping);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.ping();
    }
}

struct Worker<F> {
    scan: F,
    sender: mpsc::SyncSender<ScanResult>,
    _close_wake: WakeOnDrop,
}

impl DrmOutputSource {
    /// Starts with a cached scan. The caller requests Refresh when an active
    /// direct session needs a fresh probe. No DRM master or modeset is requested.
    pub fn new(device: DeviceFd) -> Result<(DrmProbe, Self), DrmOutputError> {
        let node = DrmNode::from_file(&device).map_err(DrmOutputError::Node)?;
        if node.ty() != NodeType::Primary {
            return Err(DrmOutputError::UnsupportedNode(node.ty()));
        }
        let device = QueryDevice(device);
        Self::spawn(node, move |kind| scan(&device, kind))
    }

    pub(in crate::backend) fn spawn(
        node: DrmNode,
        scan: impl FnMut(DrmProbeKind) -> ScanResult + Send + 'static,
    ) -> Result<(DrmProbe, Self), DrmOutputError> {
        let (ping, wake) = make_ping().map_err(DrmOutputError::Worker)?;
        let (sender, results) = mpsc::sync_channel(1);
        let probe = DrmProbe {
            node,
            shared: Arc::new(SharedRequests {
                state: Mutex::new(Requests {
                    pending: Some(DrmProbeKind::Cached),
                    stopping: false,
                }),
                ready: Condvar::new(),
            }),
            _owner: PhantomData,
        };
        let requests = probe.shared.clone();
        let worker_ping = ping.clone();
        drop(
            thread::Builder::new()
                .name("elara-drm-probe".into())
                .spawn(move || run_worker(scan, requests, sender, worker_ping))
                .map_err(DrmOutputError::Worker)?,
        );
        Ok((
            probe.clone(),
            Self {
                probe: probe.clone(),
                results,
                wake,
                ping,
                snapshot: DrmOutputSnapshot {
                    probe,
                    connectors: Vec::new(),
                },
            },
        ))
    }
}

fn run_worker(
    scan: impl FnMut(DrmProbeKind) -> ScanResult,
    requests: Arc<SharedRequests>,
    sender: mpsc::SyncSender<ScanResult>,
    ping: Ping,
) {
    // Drop scan (and its device lease), then the last sender, before notifying
    // closure. This also reports unexpected worker unwinding to the owner.
    let mut worker = Worker {
        scan,
        sender,
        _close_wake: WakeOnDrop(ping.clone()),
    };
    loop {
        let kind = {
            let mut state = requests.state.lock().unwrap();
            while !state.stopping && state.pending.is_none() {
                state = requests.ready.wait(state).unwrap();
            }
            if state.stopping {
                break;
            }
            state.pending.take().unwrap()
        };
        let result = (worker.scan)(kind);
        let stopping = requests.state.lock().unwrap().stopping;
        if stopping || worker.sender.send(result).is_err() {
            break;
        }
        ping.ping();
    }
}

impl EventSource for DrmOutputSource {
    type Event = DrmOutputEvent;
    type Metadata = DrmOutputSnapshot;
    type Ret = ();
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, io::Error>
    where
        F: FnMut(DrmOutputEvent, &mut DrmOutputSnapshot),
    {
        let mut ready = false;
        let action = self
            .wake
            .process_events(readiness, token, |(), _| ready = true)
            .map_err(io::Error::other)?;
        if !ready {
            return Ok(action);
        }
        match self.results.try_recv() {
            Ok(result) => {
                if !self.probe.stopping() {
                    let event = match result {
                        Ok(scanned) => {
                            DrmOutputEvent::Updated(replace(&mut self.snapshot.connectors, scanned))
                        }
                        Err(error) => DrmOutputEvent::Failed(error),
                    };
                    callback(event, &mut self.snapshot);
                }
                // One result per dispatch keeps input responsive even if a
                // callback requests another immediately completing probe.
                self.ping.ping();
                Ok(action)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(action),
            Err(mpsc::TryRecvError::Disconnected) => {
                let event = if self.probe.stopping() {
                    DrmOutputEvent::Stopped
                } else {
                    DrmOutputEvent::Failed(DrmOutputError::WorkerStopped)
                };
                self.probe.stop();
                callback(event, &mut self.snapshot);
                Ok(PostAction::Remove)
            }
        }
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.wake.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.wake.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.wake.unregister(poll)
    }
}

impl Drop for DrmOutputSource {
    fn drop(&mut self) {
        self.probe.stop();
    }
}
