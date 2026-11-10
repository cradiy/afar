use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
};

use calloop::{
    EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory, generic::Generic,
};
use rustix::{
    buffer::spare_capacity,
    event::{Timespec, epoll},
};

use crate::{
    Endpoint, Failure, Reply, Request,
    protocol::{REQUEST_LIMIT, RESPONSE_LIMIT, encode, response},
};

const CONNECTION_LIMIT: usize = 64;
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const IO_BUDGET: usize = 64 * 1024;
const REQUEST_BUDGET: usize = 8;

struct Peer {
    stream: UnixStream,
    input: Vec<u8>,
    output: VecDeque<Vec<u8>>,
    offset: usize,
    queued: usize,
    eof: bool,
    closing: bool,
}

impl Peer {
    fn queue(&mut self, id: Option<&str>, reply: Reply) -> bool {
        let frame = match encode(&response(id, reply), RESPONSE_LIMIT) {
            Ok(frame) => frame,
            Err(_) => encode(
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
        };
        if frame.len() > OUTPUT_LIMIT - self.queued {
            return false;
        }
        self.queued += frame.len();
        self.output.push_back(frame);
        true
    }

    fn process<F: FnMut(Request, &mut ()) -> Reply>(
        &mut self,
        callback: &mut F,
    ) -> io::Result<bool> {
        let mut budget = IO_BUDGET;
        let mut storage = [0; 8192];
        while budget > 0 && !self.eof && !self.closing && self.input.len() < REQUEST_LIMIT {
            let count = storage
                .len()
                .min(budget)
                .min(REQUEST_LIMIT - self.input.len());
            match self.stream.read(&mut storage[..count]) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(count) => {
                    self.input.extend_from_slice(&storage[..count]);
                    budget -= count;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        for _ in 0..REQUEST_BUDGET {
            if self.closing {
                break;
            }
            let Some(end) = self.input.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let frame: Vec<_> = self.input.drain(..=end).collect();
            match Request::parse(&frame) {
                Ok(request) => {
                    let id = request.id.clone();
                    if !self.queue(Some(&id), callback(request, &mut ())) {
                        return Ok(false);
                    }
                }
                Err(rejection) => {
                    self.closing = true;
                    self.input.clear();
                    if !self.queue(rejection.id.as_deref(), Err(rejection.failure)) {
                        return Ok(false);
                    }
                }
            }
        }
        if !self.closing && self.input.len() == REQUEST_LIMIT && !self.input.contains(&b'\n') {
            self.closing = true;
            self.input.clear();
            if !self.queue(
                None,
                Err(Failure::new(
                    "resource_limit",
                    "Request exceeds frame limit",
                )),
            ) {
                return Ok(false);
            }
        }
        while budget > 0 {
            let Some(frame) = self.output.front() else {
                break;
            };
            let end = frame.len().min(self.offset + budget);
            match self.stream.write(&frame[self.offset..end]) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    self.offset += count;
                    self.queued -= count;
                    budget -= count;
                    if self.offset == frame.len() {
                        self.output.pop_front();
                        self.offset = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(!((self.eof || self.closing) && !self.input.contains(&b'\n') && self.output.is_empty()))
    }
}

/// One outer readiness descriptor; inner epoll rotates one peer per owner turn.
pub struct Source {
    endpoint: Endpoint,
    readiness: Generic<OwnedFd>,
    peers: HashMap<u64, Peer>,
    next_id: u64,
    events: Vec<epoll::Event>,
}

impl Source {
    pub fn new(endpoint: Endpoint) -> io::Result<Self> {
        let fd = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        epoll::add(
            &fd,
            &endpoint.listener,
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )?;
        Ok(Self {
            endpoint,
            readiness: Generic::new(fd, Interest::READ, Mode::Level),
            peers: HashMap::new(),
            next_id: 0,
            events: Vec::with_capacity(1),
        })
    }

    fn dispatch<F: FnMut(Request, &mut ()) -> Reply>(
        &mut self,
        callback: &mut F,
    ) -> io::Result<()> {
        self.events.clear();
        match epoll::wait(
            self.readiness.get_ref(),
            spare_capacity(&mut self.events),
            Some(&Timespec::default()),
        ) {
            Ok(_) => (),
            Err(rustix::io::Errno::INTR) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let Some(event) = self.events.first() else {
            return Ok(());
        };
        let id = event.data.u64();
        if id == 0 {
            let Some(mut stream) = self.endpoint.accept()? else {
                return Ok(());
            };
            if self.peers.len() == CONNECTION_LIMIT {
                let error = response(
                    None,
                    Err(Failure::new("resource_limit", "Connection limit reached")),
                );
                // The contract permits a best-effort uncorrelated rejection.
                let _ = stream.write(&encode(&error, RESPONSE_LIMIT).unwrap());
                return Ok(());
            }
            self.next_id = self
                .next_id
                .checked_add(1)
                .expect("connection counter exhausted");
            let id = self.next_id;
            epoll::add(
                self.readiness.get_ref(),
                &stream,
                epoll::EventData::new_u64(id),
                epoll::EventFlags::IN | epoll::EventFlags::RDHUP,
            )?;
            self.peers.insert(
                id,
                Peer {
                    stream,
                    input: Vec::new(),
                    output: VecDeque::new(),
                    offset: 0,
                    queued: 0,
                    eof: false,
                    closing: false,
                },
            );
        } else if let Some(peer) = self.peers.get_mut(&id) {
            let keep = match peer.process(callback) {
                Ok(keep) => keep,
                Err(error) => {
                    log::debug!("Control connection ended: {error}");
                    false
                }
            };
            if keep {
                let mut interest = epoll::EventFlags::empty();
                if !peer.eof && !peer.closing {
                    interest |= epoll::EventFlags::IN | epoll::EventFlags::RDHUP;
                }
                // Writable readiness also drains complete frames already in userspace.
                if !peer.output.is_empty() || peer.input.contains(&b'\n') {
                    interest |= epoll::EventFlags::OUT;
                }
                epoll::modify(
                    self.readiness.get_ref(),
                    &peer.stream,
                    epoll::EventData::new_u64(id),
                    interest,
                )?;
            } else {
                let peer = self.peers.remove(&id).unwrap();
                epoll::delete(self.readiness.get_ref(), &peer.stream)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

impl EventSource for Source {
    type Event = Request;
    type Metadata = ();
    type Ret = Reply;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Request, &mut ()) -> Reply,
    {
        let mut ready = false;
        self.readiness.process_events(readiness, token, |_, _| {
            ready = true;
            Ok(PostAction::Continue)
        })?;
        if ready {
            self.dispatch(&mut callback)?;
        }
        Ok(PostAction::Continue)
    }
    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.readiness.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.readiness.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.readiness.unregister(poll)
    }
}
