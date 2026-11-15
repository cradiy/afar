use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{fs::FileExt, net::UnixStream},
    },
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
};

use super::ObjectId;

const MAX_READS: usize = 4;

pub(super) struct Job {
    pub control: ObjectId,
    pub sequence: u64,
    pub fd: OwnedFd,
    pub size: usize,
}

pub(super) struct Outcome {
    pub control: ObjectId,
    pub sequence: u64,
    pub table: io::Result<Vec<u16>>,
}

pub(super) struct Reader {
    jobs: SyncSender<Job>,
    results: Receiver<Outcome>,
    ready: UnixStream,
    outstanding: usize,
}

impl Reader {
    pub fn new() -> io::Result<Self> {
        let (jobs, input) = mpsc::sync_channel::<Job>(MAX_READS);
        let (output, results) = mpsc::sync_channel(MAX_READS);
        let (ready, mut wake) = UnixStream::pair()?;
        ready.set_nonblocking(true)?;
        // A client fd may block in filesystem I/O. The bounded worker owns no
        // Wayland or DRM resources, and shutdown never waits for that client.
        std::thread::Builder::new()
            .name("afar-gamma-read".into())
            .spawn(move || {
                while let Ok(job) = input.recv() {
                    let result = Outcome {
                        control: job.control,
                        sequence: job.sequence,
                        table: read(job.fd, job.size),
                    };
                    if output.send(result).is_err() || wake.write_all(&[1]).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            jobs,
            results,
            ready,
            outstanding: 0,
        })
    }

    pub fn submit(&mut self, job: Job) -> Result<(), TrySendError<Job>> {
        if self.outstanding == MAX_READS {
            return Err(TrySendError::Full(job));
        }
        self.jobs.try_send(job)?;
        self.outstanding += 1;
        Ok(())
    }

    pub fn poll(&mut self) -> io::Result<Vec<Outcome>> {
        if self.outstanding == 0 {
            return Ok(Vec::new());
        }
        let mut bytes = [0; MAX_READS];
        let count = match self.ready.read(&mut bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "gamma reader stopped",
                ));
            }
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        self.outstanding -= count;
        (0..count)
            .map(|_| self.results.try_recv().map_err(io::Error::other))
            .collect()
    }
}

impl AsFd for Reader {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.ready.as_fd()
    }
}

fn read(fd: OwnedFd, size: usize) -> io::Result<Vec<u16>> {
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != (size * 6) as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "gamma fd must contain exactly three u16 ramps of the advertised size",
        ));
    }
    let mut bytes = vec![0; size * 6];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_ne_bytes)
        .collect())
}
