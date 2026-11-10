use rustix::event::{EventfdFlags, eventfd};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    io,
    os::fd::OwnedFd,
    rc::Rc,
    sync::Arc,
};

use crate::{
    Failure,
    protocol::{RESPONSE_LIMIT, encode},
};

pub(crate) const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Outbox {
    pub frames: VecDeque<Arc<[u8]>>,
    pub offset: usize,
    pub queued: usize,
    pub closed: bool,
    pub subscribed: bool,
}

impl Outbox {
    pub fn queue(&mut self, frame: Arc<[u8]>) -> bool {
        if self.closed || frame.len() > OUTPUT_LIMIT - self.queued {
            return false;
        }
        self.queued += frame.len();
        self.frames.push_back(frame);
        true
    }
}

struct Hub {
    peers: HashMap<u64, Rc<RefCell<Outbox>>>,
    subscribers: usize,
    dirty: HashSet<u64>,
}

/// The owner queues each published frame once; peers retain shared bytes.
#[derive(Clone)]
pub struct Publisher {
    hub: Rc<RefCell<Hub>>,
    wake: Rc<OwnedFd>,
}

impl Publisher {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            hub: Rc::new(RefCell::new(Hub {
                peers: HashMap::new(),
                subscribers: 0,
                dirty: HashSet::new(),
            })),
            wake: Rc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?),
        })
    }

    pub fn has_subscribers(&self) -> bool {
        self.hub.borrow().subscribers > 0
    }

    pub fn publish(&self, event: &Value) -> io::Result<()> {
        if !self.has_subscribers() {
            return Ok(());
        }
        let frame: Option<Arc<[u8]>> = encode(event, RESPONSE_LIMIT).ok().map(Into::into);
        let mut hub = self.hub.borrow_mut();
        let Hub {
            peers,
            subscribers,
            dirty,
        } = &mut *hub;
        for (id, output) in peers.iter() {
            let mut output = output.borrow_mut();
            if !output.subscribed {
                continue;
            }
            if !frame
                .as_ref()
                .is_some_and(|frame| output.queue(frame.clone()))
            {
                output.closed = true;
                output.subscribed = false;
                *subscribers -= 1;
            }
            dirty.insert(*id);
        }
        drop(hub);
        loop {
            match rustix::io::write(self.wake.as_ref(), &1_u64.to_ne_bytes()) {
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(crate) fn wake_fd(&self) -> &OwnedFd {
        &self.wake
    }
    pub(crate) fn attach(&self, id: u64, output: Rc<RefCell<Outbox>>) {
        self.hub.borrow_mut().peers.insert(id, output);
    }
    pub(crate) fn subscribe(&self, output: &Rc<RefCell<Outbox>>) {
        output.borrow_mut().subscribed = true;
        self.hub.borrow_mut().subscribers += 1;
    }
    pub(crate) fn unsubscribe(&self, output: &Rc<RefCell<Outbox>>) {
        if std::mem::take(&mut output.borrow_mut().subscribed) {
            self.hub.borrow_mut().subscribers -= 1;
        }
    }
    pub(crate) fn remove(&self, id: u64) {
        let mut hub = self.hub.borrow_mut();
        if let Some(output) = hub.peers.remove(&id)
            && output.borrow().subscribed
        {
            hub.subscribers -= 1;
        }
        hub.dirty.remove(&id);
    }
    pub(crate) fn dirty(&self) -> io::Result<Vec<u64>> {
        let mut bytes = [0; 8];
        loop {
            match rustix::io::read(self.wake.as_ref(), &mut bytes) {
                Ok(_) | Err(rustix::io::Errno::AGAIN) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(self.hub.borrow_mut().dirty.drain().collect())
    }
    pub(crate) fn retire(&self) {
        let mut hub = self.hub.borrow_mut();
        for output in hub.peers.values() {
            let mut output = output.borrow_mut();
            output.closed = true;
            output.subscribed = false;
            output.frames.clear();
            output.offset = 0;
            output.queued = 0;
        }
        hub.peers.clear();
        hub.subscribers = 0;
        hub.dirty.clear();
    }
}

pub struct Subscription {
    pub(crate) subscribed: bool,
    pub(crate) requested: bool,
}
impl Subscription {
    pub fn request(&mut self) -> Result<(), Failure> {
        if self.subscribed {
            return Err(Failure::new(
                "invalid_params",
                "Connection already has a subscription",
            ));
        }
        self.requested = true;
        Ok(())
    }
}
