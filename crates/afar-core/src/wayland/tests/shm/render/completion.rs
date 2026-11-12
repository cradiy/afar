use std::{cell::Cell, os::fd::OwnedFd, rc::Rc, sync::mpsc};

use rustix::event::{EventfdFlags, eventfd};
use smithay::{
    backend::renderer::sync::{Fence, Interrupted, SyncPoint},
    reexports::calloop::{EventLoop, PostAction},
};

use crate::backend::FrameCompletion;

use super::*;

mod scheduling;

#[derive(Debug)]
struct TestFence {
    fd: Arc<OwnedFd>,
    exportable: bool,
    wait_entered: Option<mpsc::SyncSender<()>>,
}

impl Fence for TestFence {
    fn completion_result(&self, _: Option<std::os::fd::BorrowedFd<'_>>) -> std::io::Result<()> {
        Ok(())
    }

    fn is_signaled(&self) -> bool {
        let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).unwrap() != 0
    }

    fn wait(&self) -> Result<(), Interrupted> {
        if let Some(sender) = &self.wait_entered {
            sender.send(()).unwrap();
        }
        let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
        poll(&mut fds, None).map_err(|_| Interrupted)?;
        Ok(())
    }

    fn is_exportable(&self) -> bool {
        self.exportable
    }

    fn export(&self) -> Option<OwnedFd> {
        self.exportable.then(|| self.fd.try_clone().unwrap())
    }
}

fn fence(
    exportable: bool,
    wait_entered: Option<mpsc::SyncSender<()>>,
) -> (SyncPoint, Arc<OwnedFd>) {
    let fd = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).unwrap());
    (
        TestFence {
            fd: fd.clone(),
            exportable,
            wait_entered,
        }
        .into(),
        fd,
    )
}

fn signal(fd: &OwnedFd) {
    rustix::io::write(fd, &1_u64.to_ne_bytes()).unwrap();
}

fn read_release(client: &mut TestClient) {
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_ne!(
        poll(
            &mut fds,
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        0
    );
    read.read().unwrap();
    client.queue.dispatch_pending(&mut client.probe).unwrap();
}

#[derive(Debug)]
struct LostBackendFence {
    fd: Arc<OwnedFd>,
    queries: Arc<AtomicUsize>,
    failure: Option<i32>,
    signaled: bool,
}

impl Fence for LostBackendFence {
    fn completion_result(
        &self,
        native: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> std::io::Result<()> {
        assert!(
            native.is_some(),
            "completion must retain the exported native fd"
        );
        self.failure.map_or(Ok(()), |error| {
            Err(std::io::Error::from_raw_os_error(error))
        })
    }

    fn is_signaled(&self) -> bool {
        self.queries.fetch_add(1, Ordering::Relaxed);
        self.signaled
    }

    fn wait(&self) -> Result<(), Interrupted> {
        panic!("native completion must not wait on the lost backend again");
    }

    fn is_exportable(&self) -> bool {
        true
    }

    fn export(&self) -> Option<OwnedFd> {
        Some(self.fd.try_clone().unwrap())
    }
}

#[test]
fn native_completion_preserves_execution_result_after_backend_loss_and_flushes_buffer_release() {
    for signaled in [false, true] {
        for failure in [None, Some(rustix::io::Errno::IO.raw_os_error())] {
            completion_after_backend_loss(failure, signaled);
        }
    }
}

fn completion_after_backend_loss(failure: Option<i32>, signaled: bool) {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let elements = tree::tree(&server, &id, &mut renderer);
    surface.destroy();
    client.sync(&mut server);
    server.take_output_update();
    let signal_fd = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).unwrap());
    let queries = Arc::new(AtomicUsize::new(0));
    let sync: SyncPoint = LostBackendFence {
        fd: signal_fd.clone(),
        queries: queries.clone(),
        failure,
        signaled,
    }
    .into();
    if signaled {
        signal(&signal_fd);
    }
    let observed = sync.clone();
    let completion = FrameCompletion::new(sync, elements).unwrap();
    let queued_queries = queries.load(Ordering::Relaxed);
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(WaylandSource::new(server).unwrap(), |_, _, _| {
            Ok(PostAction::Continue)
        })
        .unwrap();
    let owner = std::thread::current().id();
    event_loop
        .handle()
        .insert_source(completion, move |(resources, result), _, count| {
            assert_eq!(result.err().and_then(|error| error.raw_os_error()), failure);
            assert_eq!(std::thread::current().id(), owner);
            assert!(
                observed.is_reached(),
                "native completion was lost by a second backend query"
            );
            observed.wait().unwrap();
            assert_eq!(queries.load(Ordering::Relaxed), queued_queries);
            drop(resources);
            *count += 1;
        })
        .unwrap();
    let mut completions = 0;
    if !signaled {
        event_loop
            .dispatch(Duration::ZERO, &mut completions)
            .unwrap();
        assert_eq!(completions, 0);
        assert_eq!(buffer.releases(), 0);
        signal(&signal_fd);
    }
    event_loop
        .dispatch(Duration::from_secs(2), &mut completions)
        .unwrap();
    assert_eq!(completions, 1);
    // The other source flushes the release before sleeping; no client request
    // or periodic render tick is needed to trigger that flush.
    event_loop
        .dispatch(Duration::ZERO, &mut completions)
        .unwrap();
    read_release(&mut client);
    assert_eq!(buffer.releases(), 1);
    assert_eq!(completions, 1);
    drop(event_loop);
    wait_for_pool_cleanup(&buffer.file);
}

#[test]
fn already_completed_frames_deliver_non_send_resources_once_on_the_owner_thread() {
    let held = Rc::new(Cell::new(false));
    let payload = held.clone();
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(
            FrameCompletion::new(SyncPoint::signaled(), payload).unwrap(),
            |(resources, result), _, count| {
                result.unwrap();
                resources.set(true);
                *count += 1;
            },
        )
        .unwrap();
    let mut completions = 0;
    event_loop
        .dispatch(Duration::ZERO, &mut completions)
        .unwrap();
    assert!(held.get());
    event_loop
        .dispatch(Duration::ZERO, &mut completions)
        .unwrap();
    assert_eq!(completions, 1);
    assert_eq!(Rc::strong_count(&held), 1);
}

struct DropProbe(Arc<AtomicUsize>);
impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn cancelling_pending_completion_drains_the_fence_before_releasing_resources() {
    let (sync, signal_fd) = fence(true, None);
    let drops = Arc::new(AtomicUsize::new(0));
    let source = FrameCompletion::new(sync, DropProbe(drops.clone())).unwrap();
    let (start_tx, start_rx) = mpsc::sync_channel(1);
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        start_tx.send(()).unwrap();
        drop(source);
        done_tx.send(()).unwrap();
    });
    start_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    signal(&signal_fd);
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn unexportable_pending_fences_return_resources_for_explicit_teardown_instead_of_blocking() {
    let (wait_tx, wait_rx) = mpsc::sync_channel(1);
    let (sync, signal_fd) = fence(false, Some(wait_tx));
    let drops = Arc::new(AtomicUsize::new(0));
    let error = match FrameCompletion::new(sync, DropProbe(drops.clone())) {
        Err(error) => error,
        Ok(_) => panic!("pending unexportable fence was accepted"),
    };
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let worker = std::thread::spawn(move || error.wait());
    wait_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    signal(&signal_fd);
    let resources = worker.join().unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(resources);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}
