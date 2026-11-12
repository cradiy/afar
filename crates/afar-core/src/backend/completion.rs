use std::{
    fmt, io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    sync::Arc,
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::{
    backend::renderer::sync::SyncPoint,
    reexports::calloop::{
        self, EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
        generic::Generic,
    },
};

fn fence_events(fd: BorrowedFd<'_>, timeout: Option<&Timespec>) -> io::Result<PollFlags> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    loop {
        match poll(&mut fds, timeout) {
            Err(rustix::io::Errno::INTR) => continue,
            result => {
                result?;
                return Ok(fds[0].revents());
            }
        }
    }
}

struct FrameHold<T> {
    sync: SyncPoint,
    native: Option<Arc<OwnedFd>>,
    resources: Option<T>,
}

impl<T> FrameHold<T> {
    fn drain(&self) {
        if let Some(fd) = &self.native {
            let events = fence_events(fd.as_fd(), None).expect("owned native fence is pollable");
            assert!(
                events.contains(PollFlags::IN),
                "native fence closed without completion"
            );
            self.sync.mark_reached();
        } else {
            // Fence::wait explicitly requires retrying Interrupted.
            while self.sync.wait().is_err() {}
        }
    }

    fn take_resources(mut self) -> T {
        // Native-fd readiness is authoritative even after the original backend
        // can no longer query its fence. Resource owners may hold other clones.
        if self.native.is_some() {
            self.sync.mark_reached();
        }
        self.resources
            .take()
            .expect("frame resources are retired once")
    }
}

impl<T> Drop for FrameHold<T> {
    fn drop(&mut self) {
        if self.resources.is_some() {
            self.drain();
        }
    }
}

/// Owns an unfinished frame whose fence cannot be exported. The caller can
/// retain this error for teardown; waiting or dropping it drains the GPU work.
pub struct UnexportableFrame<T> {
    frame: FrameHold<T>,
}

impl<T> UnexportableFrame<T> {
    /// Blocks until rendering finishes, then returns the retained resources.
    pub fn wait(self) -> T {
        self.frame.drain();
        self.frame.take_resources()
    }
}

impl<T> fmt::Debug for UnexportableFrame<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnexportableFrame").finish_non_exhaustive()
    }
}

impl<T> fmt::Display for UnexportableFrame<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unfinished frame fence cannot be exported as a native fd")
    }
}

impl<T> std::error::Error for UnexportableFrame<T> {}

/// A one-shot completion source owning one frame's resources. Normal completion
/// never waits: a native fd wakes Calloop, or an already finished frame uses its
/// lifecycle event. There is no retained queue or polling timer.
/// The callback returns resources safe to retire together with the execution
/// result. A failed result must not advance presentation or frame pacing.
/// Successful execution does not establish host presentation.
///
/// Keep the source alive across output removal until completion. Cancelling or
/// dropping a pending source drains its GPU work before releasing resources;
/// this blocking path is for teardown, not normal frame scheduling.
pub struct FrameCompletion<T> {
    fence: Option<Generic<Arc<OwnedFd>>>,
    frame: Option<FrameHold<T>>,
    ready_token: Option<Token>,
}

impl<T> FrameCompletion<T> {
    pub fn new(sync: SyncPoint, resources: T) -> Result<Self, UnexportableFrame<T>> {
        let mut frame = FrameHold {
            sync,
            native: None,
            resources: Some(resources),
        };
        // Even an already signaled native fence may carry an execution error.
        // Keep its fd so result inspection survives backend/device loss.
        if frame.sync.is_exportable() {
            frame.native = frame.sync.export().map(Arc::new);
        }
        if frame.native.is_none() && !frame.sync.is_reached() {
            return Err(UnexportableFrame { frame });
        }
        Ok(Self {
            fence: frame
                .native
                .as_ref()
                .map(|fd| Generic::new(fd.clone(), Interest::READ, Mode::Level)),
            frame: Some(frame),
            ready_token: None,
        })
    }
}

impl<T> EventSource for FrameCompletion<T> {
    type Event = (T, io::Result<()>);
    type Metadata = ();
    type Ret = ();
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
        if let Some(fence) = &mut self.fence {
            let frame = &mut self.frame;
            fence.process_events(readiness, token, |_, fd| {
                // Only POLLIN proves sync_file completion. Check it directly
                // because Calloop does not preserve error/hangup distinctions.
                let events = fence_events(fd.as_fd(), Some(&Timespec::default()))?;
                if !events.contains(PollFlags::IN) {
                    return Err(io::Error::other("native fence woke without completion"));
                }
                let frame = frame.take().expect("completion is delivered once");
                let result = frame
                    .sync
                    .completion_result(frame.native.as_ref().map(|fd| fd.as_fd()));
                let resources = frame.take_resources();
                callback((resources, result), &mut ());
                Ok(PostAction::Remove)
            })
        } else if self.ready_token == Some(token) {
            let frame = self.frame.take().expect("completion is delivered once");
            let result = frame.sync.completion_result(None);
            let resources = frame.take_resources();
            callback((resources, result), &mut ());
            Ok(PostAction::Remove)
        } else {
            Ok(PostAction::Continue)
        }
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.ready_token = Some(factory.token());
        if let Some(fence) = &mut self.fence {
            fence.register(poll, factory)?;
        }
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.ready_token = Some(factory.token());
        if let Some(fence) = &mut self.fence {
            fence.reregister(poll, factory)?;
        }
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        if let Some(fence) = &mut self.fence {
            fence.unregister(poll)?;
        }
        self.ready_token = None;
        Ok(())
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        Ok((self.fence.is_none() && self.frame.is_some()).then(|| {
            (
                Readiness::EMPTY,
                self.ready_token
                    .expect("registered completion source has a token"),
            )
        }))
    }
}
