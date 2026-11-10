use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    rc::Rc,
};

use calloop::{
    EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory, generic::Generic,
};
use rustix::{
    buffer::spare_capacity,
    event::{Timespec, epoll},
};

use crate::{
    Endpoint, Failure, Incoming, Publisher, Reply, Request,
    protocol::{REQUEST_LIMIT, RESPONSE_LIMIT, encode, response},
    publisher::Outbox,
};

const CONNECTION_LIMIT: usize = 64;
const IO_BUDGET: usize = 64 * 1024;
const REQUEST_BUDGET: usize = 8;

struct Peer {
    stream: UnixStream,
    input: Vec<u8>,
    output: Rc<RefCell<Outbox>>,
    publisher: Publisher,
    connection: u64,
    eof: bool,
    closing: bool,
}

impl Peer {
    fn queue(&mut self, id: Option<&str>, reply: Reply) -> Option<bool> {
        self.output.borrow_mut().reply(id, reply)
    }

    fn process<F: FnMut(Incoming, &mut ()) -> io::Result<()>>(
        &mut self,
        callback: &mut F,
    ) -> io::Result<bool> {
        if self.output.borrow().closed {
            return Ok(false);
        }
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
                    let duplicate = self.output.borrow().pending.contains(&id);
                    if duplicate {
                        self.closing = true;
                        self.publisher.unsubscribe(&self.output);
                        self.output.borrow_mut().rejecting = true;
                        self.input.clear();
                        if self
                            .queue(
                                Some(&id),
                                Err(Failure::new("invalid_request", "Request ID is outstanding")),
                            )
                            .is_none()
                        {
                            return Ok(false);
                        }
                    } else if self.output.borrow().pending.len() == 64 {
                        if self
                            .queue(
                                Some(&id),
                                Err(Failure::new(
                                    "resource_limit",
                                    "Outstanding request limit reached",
                                )),
                            )
                            .is_none()
                        {
                            return Ok(false);
                        }
                    } else {
                        self.output.borrow_mut().pending.insert(id);
                        callback(self.publisher.incoming(self.connection, request), &mut ())?;
                        if self.output.borrow().closed {
                            return Ok(false);
                        }
                    }
                }
                Err(rejection) => {
                    self.closing = true;
                    self.publisher.unsubscribe(&self.output);
                    self.output.borrow_mut().rejecting = true;
                    self.input.clear();
                    if self
                        .queue(rejection.id.as_deref(), Err(rejection.failure))
                        .is_none()
                    {
                        return Ok(false);
                    }
                }
            }
        }
        if !self.closing && self.input.len() == REQUEST_LIMIT && !self.input.contains(&b'\n') {
            self.closing = true;
            self.publisher.unsubscribe(&self.output);
            self.output.borrow_mut().rejecting = true;
            self.input.clear();
            if self
                .queue(
                    None,
                    Err(Failure::new(
                        "resource_limit",
                        "Request exceeds frame limit",
                    )),
                )
                .is_none()
            {
                return Ok(false);
            }
        }
        if self.eof && !self.input.contains(&b'\n') {
            self.input.clear();
        }
        let mut output = self.output.borrow_mut();
        if output.closed {
            return Ok(false);
        }
        while budget > 0 {
            let Some(frame) = output.frames.front() else {
                break;
            };
            let end = frame.len().min(output.offset + budget);
            match self.stream.write(&frame[output.offset..end]) {
                Ok(0) => return Ok(false),
                Ok(count) => {
                    let length = frame.len();
                    output.offset += count;
                    output.queued -= count;
                    budget -= count;
                    if output.offset == length {
                        output.frames.pop_front();
                        output.offset = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(
            !((self.closing || (self.eof && !output.subscribed && output.pending.is_empty()))
                && !self.input.contains(&b'\n')
                && output.frames.is_empty()),
        )
    }
}

/// One outer readiness descriptor; inner epoll rotates one peer per owner turn.
pub struct Source {
    endpoint: Endpoint,
    readiness: Generic<OwnedFd>,
    peers: HashMap<u64, Peer>,
    next_id: u64,
    events: Vec<epoll::Event>,
    publisher: Publisher,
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
        let publisher = Publisher::new()?;
        epoll::add(
            &fd,
            publisher.wake_fd(),
            epoll::EventData::new_u64(1),
            epoll::EventFlags::IN,
        )?;
        Ok(Self {
            endpoint,
            readiness: Generic::new(fd, Interest::READ, Mode::Level),
            peers: HashMap::new(),
            next_id: 1,
            events: Vec::with_capacity(1),
            publisher,
        })
    }

    pub fn publisher(&self) -> Publisher {
        self.publisher.clone()
    }

    fn dispatch<F: FnMut(Incoming, &mut ()) -> io::Result<()>>(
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
        let flags = event.flags;
        if id == 1 {
            for id in self.publisher.dirty()? {
                self.update_interest(id)?;
            }
        } else if id == 0 {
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
            let output = Rc::new(RefCell::new(Outbox::default()));
            self.publisher.attach(id, output.clone());
            self.peers.insert(
                id,
                Peer {
                    stream,
                    input: Vec::new(),
                    output,
                    publisher: self.publisher.clone(),
                    connection: id,
                    eof: false,
                    closing: false,
                },
            );
        } else if let Some(peer) = self.peers.get_mut(&id) {
            let keep = if flags.contains(epoll::EventFlags::HUP) {
                false
            } else {
                match peer.process(callback) {
                    Ok(keep) => keep,
                    Err(error) => {
                        log::debug!("Control connection ended: {error}");
                        false
                    }
                }
            };
            if keep {
                self.update_interest(id)?;
            } else {
                self.remove_peer(id)?;
            }
        }

        Ok(())
    }
    fn remove_peer(&mut self, id: u64) -> io::Result<()> {
        if let Some(peer) = self.peers.remove(&id) {
            self.publisher.remove(id);
            epoll::delete(self.readiness.get_ref(), &peer.stream)?;
        }
        Ok(())
    }

    fn update_interest(&mut self, id: u64) -> io::Result<()> {
        let Some(peer) = self.peers.get(&id) else {
            return Ok(());
        };
        let output = peer.output.borrow();
        if output.closed {
            drop(output);
            return self.remove_peer(id);
        }
        let mut interest = epoll::EventFlags::empty();
        if !peer.eof && !peer.closing {
            interest |= epoll::EventFlags::IN | epoll::EventFlags::RDHUP;
        }
        if !output.frames.is_empty() || peer.input.contains(&b'\n') {
            interest |= epoll::EventFlags::OUT;
        }
        epoll::modify(
            self.readiness.get_ref(),
            &peer.stream,
            epoll::EventData::new_u64(id),
            interest,
        )?;
        Ok(())
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.publisher.retire();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

impl EventSource for Source {
    type Event = Incoming;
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
        F: FnMut(Incoming, &mut ()) -> io::Result<()>,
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
