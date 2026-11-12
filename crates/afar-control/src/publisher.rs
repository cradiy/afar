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
    Failure, Reply, Request,
    protocol::{RESPONSE_LIMIT, encode, response},
};

pub(crate) const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Outbox {
    pub frames: VecDeque<Arc<[u8]>>,
    pub offset: usize,
    pub queued: usize,
    pub closed: bool,
    pub subscribed: bool,
    pub rejecting: bool,
    pub pending: HashSet<String>,
}

impl Outbox {
    pub fn reply(&mut self, id: Option<&str>, reply: Reply) -> Option<bool> {
        let success = reply.is_ok();
        let (frame, fits) = match encode(&response(id, reply), RESPONSE_LIMIT) {
            Ok(frame) => (frame, true),
            Err(_) => (
                encode(
                    &response(
                        id,
                        Err(Failure::new(
                            "resource_limit",
                            "Response exceeds frame limit",
                        )),
                    ),
                    RESPONSE_LIMIT,
                )
                .unwrap(),
                false,
            ),
        };
        self.queue(frame.into()).then_some(success && fits)
    }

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

    pub fn connection_is_live(&self, connection: u64) -> bool {
        self.hub
            .borrow()
            .peers
            .get(&connection)
            .is_some_and(|output| !output.borrow().closed && !output.borrow().rejecting)
    }

    /// Queue an owner-specific notification without creating a desktop subscription.
    pub fn send_to(&self, connection: u64, event: &Value) -> io::Result<()> {
        let frame = encode(event, RESPONSE_LIMIT)?;
        let mut hub = self.hub.borrow_mut();
        let Some(output) = hub.peers.get(&connection).cloned() else {
            return Ok(());
        };
        let mut output = output.borrow_mut();
        if output.closed || output.rejecting {
            return Ok(());
        }
        if !output.queue(frame.into()) {
            output.closed = true;
        }
        hub.dirty.insert(connection);
        drop(output);
        drop(hub);
        self.wake()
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
        self.wake()
    }

    fn wake(&self) -> io::Result<()> {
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
    fn respond(&self, connection: u64, id: &str, subscribe: bool, reply: Reply) -> io::Result<()> {
        let mut hub = self.hub.borrow_mut();
        let Some(output) = hub.peers.get(&connection).cloned() else {
            return Ok(());
        };
        let mut output = output.borrow_mut();
        if output.closed || output.rejecting {
            return Ok(());
        }
        assert!(
            output.pending.remove(id),
            "reply must complete an outstanding request"
        );
        match output.reply(Some(id), reply) {
            Some(true) if subscribe => {
                output.subscribed = true;
                hub.subscribers += 1;
            }
            Some(_) => (),
            None => output.closed = true,
        }
        hub.dirty.insert(connection);
        drop(output);
        drop(hub);
        self.wake()
    }

    pub(crate) fn incoming(&self, connection: u64, request: Request) -> Incoming {
        let id = request.id.clone();
        Incoming {
            request,
            responder: Responder {
                connection,
                id,
                publisher: self.clone(),
                subscribe: false,
            },
        }
    }

    pub(crate) fn unsubscribe(&self, output: &Rc<RefCell<Outbox>>) {
        if std::mem::take(&mut output.borrow_mut().subscribed) {
            self.hub.borrow_mut().subscribers -= 1;
        }
    }
    pub(crate) fn remove(&self, id: u64) {
        let mut hub = self.hub.borrow_mut();
        if let Some(output) = hub.peers.remove(&id) {
            let mut output = output.borrow_mut();
            if output.subscribed {
                hub.subscribers -= 1;
            }
            output.closed = true;
            output.subscribed = false;
            output.frames.clear();
            output.pending.clear();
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
            output.pending.clear();
            output.offset = 0;
            output.queued = 0;
        }
        hub.peers.clear();
        hub.subscribers = 0;
        hub.dirty.clear();
    }
}

pub struct Incoming {
    pub request: Request,
    pub responder: Responder,
}

#[must_use = "An admitted request must be answered or retained for asynchronous completion"]
pub struct Responder {
    publisher: Publisher,
    connection: u64,
    id: String,
    subscribe: bool,
}

impl Responder {
    pub fn connection(&self) -> u64 {
        self.connection
    }

    pub fn subscribe(&mut self) -> Result<(), Failure> {
        let hub = self.publisher.hub.borrow();
        if hub
            .peers
            .get(&self.connection)
            .is_some_and(|output| output.borrow().subscribed)
        {
            return Err(Failure::new(
                "invalid_params",
                "Connection already has a subscription",
            ));
        }
        self.subscribe = true;
        Ok(())
    }

    pub fn respond(self, reply: Reply) -> io::Result<()> {
        self.publisher
            .respond(self.connection, &self.id, self.subscribe, reply)
    }
}
