use async_channel::Receiver;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    io,
    os::{fd::AsFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use crate::{
    Result, Source, SourceTarget,
    capture::{self, Capture},
    video::Video,
};

pub async fn discover(path: PathBuf) -> Result<Vec<Source>> {
    let (stop, control) = UnixStream::pair()?;
    let (send, receive) = async_channel::bounded(1);
    thread::Builder::new()
        .name("afar-capture-sources".into())
        .spawn(move || {
            let result = Capture::connect(&path, control.as_fd())
                .map(|capture| capture.sources())
                .map_err(|error| error.to_string());
            let _ = send.send_blocking(result);
        })?;
    let sources = receive.recv().await?;
    drop(stop);
    sources.map_err(Into::into)
}

pub struct PendingStream {
    pub running: RunningStream,
    pub ready: Receiver<std::result::Result<u32, String>>,
}
pub struct RunningStream {
    stop: Option<UnixStream>,
    pub ended: Receiver<std::result::Result<(), String>>,
}
impl Drop for RunningStream {
    fn drop(&mut self) {
        self.stop.take();
    }
}
impl RunningStream {
    pub fn start(path: PathBuf, target: SourceTarget, cursor: bool) -> io::Result<PendingStream> {
        let (stop, control) = UnixStream::pair()?;
        let (ready, receive) = async_channel::bounded(1);
        let (end, ended) = async_channel::bounded(1);
        thread::Builder::new()
            .name("afar-screencast".into())
            .spawn(move || {
                let result =
                    run(&path, target, cursor, control, &ready).map_err(|error| error.to_string());
                if let Err(error) = &result {
                    let _ = ready.try_send(Err(error.clone()));
                }
                let _ = end.try_send(result);
            })?;
        Ok(PendingStream {
            running: Self {
                stop: Some(stop),
                ended,
            },
            ready: receive,
        })
    }
    pub async fn stop(&mut self) {
        self.stop.take();
        let _ = self.ended.recv().await;
    }
}

pub fn wayland_socket() -> io::Result<PathBuf> {
    capture::socket()
}

fn run(
    path: &Path,
    target: SourceTarget,
    cursor: bool,
    stop: UnixStream,
    ready: &async_channel::Sender<std::result::Result<u32, String>>,
) -> Result<()> {
    let mut capture = Capture::connect(path, stop.as_fd())?;
    capture.select(&target, cursor, stop.as_fd())?;
    let video = Video::new(capture.size()?)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut started = false;
    let mut next_frame = Instant::now();
    loop {
        capture.dispatch_pending()?;
        if let Some(frame) = capture.take_frame()? {
            video.submit(frame.size, frame.pixels)?;
        }
        video.iterate()?;
        if !started && let Some(node) = video.node() {
            ready
                .try_send(Ok(node))
                .map_err(|_| "ScreenCast request was cancelled")?;
            started = true;
        }
        let now = Instant::now();
        if video.active() && now >= next_frame {
            if video.wants_frame() && !capture.in_flight() {
                capture.request()?;
            }
            next_frame = now + Duration::from_nanos(1_000_000_000 / 60);
        }
        capture.flush()?;
        let wayland = capture.fd();
        let pipewire = video.fd();
        let mut fds = [
            PollFd::new(&stop, PollFlags::IN),
            PollFd::new(&wayland, PollFlags::IN),
            PollFd::new(&pipewire, PollFlags::IN),
        ];
        let tick = video.active().then_some(next_frame);
        let wake = if started {
            tick
        } else {
            Some(tick.map_or(deadline, |tick| tick.min(deadline)))
        };
        let timeout = wake
            .map(|wake| Timespec::try_from(wake.saturating_duration_since(Instant::now())))
            .transpose()?;
        if poll(&mut fds, timeout.as_ref())? == 0 {
            if !started && Instant::now() >= deadline {
                return Err("PipeWire stream registration timed out".into());
            }
            continue;
        }
        if !fds[0].revents().is_empty() {
            return Ok(());
        }
        let input = !fds[1].revents().is_empty();
        if input {
            capture.read()?;
        }
    }
}
