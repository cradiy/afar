use std::{
    collections::HashMap,
    io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
};

use rustix::event::epoll;
use smithay::reexports::wayland_server::backend::{ClientId, DisconnectReason, Handle};

/// Aggregates backend request readiness and clients waiting for output capacity.
/// Only blocked clients are watched for writes; successful flushes remove them.
pub(super) struct Transport {
    // Close the poller before its watched descriptors on teardown.
    poll: OwnedFd,
    clients: HashMap<ClientId, ClientSocket>,
}

struct ClientSocket {
    socket: UnixStream,
    waiting_for_write: bool,
}

impl Transport {
    pub(super) fn new(display: BorrowedFd<'_>, acquire: BorrowedFd<'_>) -> io::Result<Self> {
        let poll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        epoll::add(
            &poll,
            display,
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )?;
        epoll::add(
            &poll,
            acquire,
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )?;
        Ok(Self {
            poll,
            clients: HashMap::new(),
        })
    }

    pub(super) fn insert(&mut self, id: ClientId, socket: UnixStream) {
        self.clients.insert(
            id,
            ClientSocket {
                socket,
                waiting_for_write: false,
            },
        );
    }

    pub(super) fn watch(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        epoll::add(
            &self.poll,
            fd,
            epoll::EventData::new_u64(0),
            epoll::EventFlags::IN,
        )?;
        Ok(())
    }

    pub(super) fn unwatch(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        epoll::delete(&self.poll, fd)?;
        Ok(())
    }

    pub(super) fn retire(&mut self, id: &ClientId) -> io::Result<()> {
        if let Some(client) = self.clients.remove(id)
            && client.waiting_for_write
        {
            epoll::delete(&self.poll, &client.socket)?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, handle: &mut Handle) -> io::Result<()> {
        for (id, client) in &mut self.clients {
            let blocked = match handle.flush(Some(id.clone())) {
                Ok(()) => false,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => true,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::NotConnected
                    ) =>
                {
                    handle.kill_client(id.clone(), DisconnectReason::ConnectionClosed);
                    false
                }
                Err(error) => return Err(error),
            };
            if blocked != client.waiting_for_write {
                if blocked {
                    epoll::add(
                        &self.poll,
                        &client.socket,
                        epoll::EventData::new_u64(0),
                        epoll::EventFlags::OUT,
                    )?;
                } else {
                    epoll::delete(&self.poll, &client.socket)?;
                }
                client.waiting_for_write = blocked;
            }
        }
        Ok(())
    }
}

impl AsFd for Transport {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.poll.as_fd()
    }
}
