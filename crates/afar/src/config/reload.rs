use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    io,
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

use calloop::{
    EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
    channel::{self, Channel},
    generic::Generic,
};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

use super::{Error, FileSelection, Settings};
use afar_control::{Failure, Responder, json};

type Preparation = Result<Option<Settings>, Error>;
const CONTROL_WORK_LIMIT: usize = 8;

enum Work {
    Watch(u64),
    Reload(u64),
    Check(u64),
}
enum Prepared {
    Reload(u64, Preparation),
    ControlReload(u64, Result<Settings, Error>),
    Retired(u64),
    Checked(u64, Result<(), Error>),
}

pub(crate) enum Event {
    Requested(u64),
    Prepared {
        candidate: u64,
        path: PathBuf,
        result: Box<Preparation>,
    },
    WatchFailed(io::Error),
    WorkerStopped(io::Error),
}

#[derive(Default)]
struct Request {
    latest: Option<u64>,
    controls: VecDeque<Work>,
    generation: u64,
    stopping: bool,
}

/// One directory watch and one bounded preparation worker. Only this source
/// admits generations; a slow preparation cannot overwrite a later request.
pub(crate) struct ReloadSource {
    watcher: Generic<OwnedFd>,
    results: Option<Channel<Prepared>>,
    checks: HashMap<u64, Responder>,
    next_check: u64,
    reloading: HashSet<u64>,
    request: Arc<(Mutex<Request>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    selection: FileSelection,
    watch: i32,
    directory: PathBuf,
    name: OsString,
    watching: bool,
    generation: u64,
    preparing: bool,
}

impl ReloadSource {
    pub fn new(selection: FileSelection) -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let (directory, name) = watch_target(&selection)?;
        let watch = add_watch(&fd, &directory)?;
        let (sender, receiver) = channel::sync_channel(1);
        let request = Arc::new((Mutex::new(Request::default()), Condvar::new()));
        let work = request.clone();
        let file = selection.clone();
        let worker = thread::Builder::new()
            .name("afar-config".into())
            .spawn(move || {
                let mut prefer_control = true;
                loop {
                    let job = {
                        let (lock, wake) = &*work;
                        let mut request = lock.lock().unwrap();
                        while request.latest.is_none()
                            && request.controls.is_empty()
                            && !request.stopping
                        {
                            request = wake.wait(request).unwrap();
                        }
                        if request.stopping {
                            return;
                        }
                        let job = if !request.controls.is_empty()
                            && (prefer_control || request.latest.is_none())
                        {
                            request.controls.pop_front().unwrap()
                        } else {
                            Work::Watch(request.latest.take().unwrap())
                        };
                        prefer_control = matches!(job, Work::Watch(_));
                        job
                    };
                    let result = match job {
                        Work::Watch(generation) => Prepared::Reload(generation, file.load()),
                        Work::Reload(generation) => {
                            let current = work.0.lock().unwrap().generation;
                            if current != generation {
                                Prepared::Retired(generation)
                            } else {
                                Prepared::ControlReload(generation, file.load_required())
                            }
                        }
                        Work::Check(id) => Prepared::Checked(id, file.check()),
                    };
                    if sender.send(result).is_err() {
                        return;
                    }
                }
            })?;
        let mut source = Self {
            watcher: Generic::new(fd, Interest::READ, Mode::Level),
            results: Some(receiver),
            checks: HashMap::new(),
            next_check: 0,
            reloading: HashSet::new(),
            request,
            worker: Some(worker),
            selection,
            watch,
            directory,
            name,
            watching: true,
            generation: 0,
            preparing: false,
        };
        // Close the load/watch startup race without holding input dispatch on disk I/O.
        source.reload();
        Ok(source)
    }

    fn advance(&mut self) -> u64 {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("configuration generation exhausted");
        self.preparing = true;
        self.generation
    }

    pub fn reload(&mut self) -> u64 {
        let candidate = self.advance();
        let (lock, wake) = &*self.request;
        let mut request = lock.lock().unwrap();
        request.generation = candidate;
        request.latest = Some(candidate);
        wake.notify_one();
        candidate
    }

    pub fn control_reload(&mut self) -> Result<u64, Failure> {
        self.control_capacity()?;
        let candidate = self.advance();
        self.reloading.insert(candidate);
        let (lock, wake) = &*self.request;
        let mut request = lock.lock().unwrap();
        request.generation = candidate;
        request.latest = None;
        request.controls.push_back(Work::Reload(candidate));
        wake.notify_one();
        Ok(candidate)
    }

    fn control_capacity(&self) -> Result<(), Failure> {
        if self.checks.len() + self.reloading.len() == CONTROL_WORK_LIMIT {
            return Err(Failure::new(
                "resource_limit",
                "Configuration preparation limit reached",
            ));
        }
        Ok(())
    }

    pub fn check(&mut self, responder: Responder) -> io::Result<()> {
        if let Err(error) = self.control_capacity() {
            return responder.respond(Err(error));
        }
        self.next_check = self
            .next_check
            .checked_add(1)
            .expect("configuration check counter exhausted");
        let id = self.next_check;
        self.checks.insert(id, responder);
        let (lock, wake) = &*self.request;
        lock.lock().unwrap().controls.push_back(Work::Check(id));
        wake.notify_one();
        Ok(())
    }

    pub fn path(&self) -> &std::path::Path {
        &self.selection.path
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn preparing(&self) -> bool {
        self.preparing
    }

    fn rearm(&mut self, changed_watch: bool, invalidated: bool) -> io::Result<()> {
        let (directory, name) = watch_target(&self.selection)?;
        if directory != self.directory || changed_watch {
            if !invalidated {
                inotify::remove_watch(self.watcher.get_ref(), self.watch)?;
            }
            self.watch = add_watch(self.watcher.get_ref(), &directory)?;
            self.directory = directory;
        }
        self.name = name;
        Ok(())
    }
}

fn watch_target(selection: &FileSelection) -> io::Result<(PathBuf, OsString)> {
    let mut target = selection.path.clone();
    loop {
        let parent = target
            .parent()
            .ok_or_else(|| io::Error::other("configuration has no parent directory"))?;
        match parent.metadata() {
            Ok(metadata) if metadata.is_dir() => {
                return Ok((parent.to_path_buf(), target.file_name().unwrap().into()));
            }
            Ok(_) => return Err(io::Error::other("configuration parent is not a directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                target = parent.to_path_buf();
            }
            Err(error) => return Err(error),
        }
    }
}

fn add_watch(fd: &OwnedFd, path: &PathBuf) -> io::Result<i32> {
    Ok(inotify::add_watch(
        fd,
        path,
        WatchFlags::ONLYDIR
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVED_TO
            | WatchFlags::MOVED_FROM
            | WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::ATTRIB
            | WatchFlags::DELETE_SELF
            | WatchFlags::MOVE_SELF,
    )?)
}

impl EventSource for ReloadSource {
    type Event = Event;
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
        F: FnMut(Event, &mut ()) -> io::Result<()>,
    {
        let mut changed = false;
        let mut invalidated = false;
        let mut changed_watch = false;
        let mut watch_error = None;
        if self.watching {
            let name = &self.name;
            let watch = self.watch;
            // Observe queued file changes before admitting a ready worker result,
            // regardless of which of the source's descriptors woke this turn.
            {
                let mut storage = [MaybeUninit::uninit(); 65536];
                let mut reader = inotify::Reader::new(self.watcher.get_ref(), &mut storage);
                loop {
                    let event = match reader.next() {
                        Ok(event) => event,
                        Err(rustix::io::Errno::AGAIN) => break,
                        Err(error) => {
                            watch_error = Some(io::Error::from(error));
                            break;
                        }
                    };
                    if event.events().contains(ReadFlags::QUEUE_OVERFLOW) {
                        changed = true;
                    }
                    if event.wd() == watch {
                        if event.events().intersects(
                            ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED,
                        ) {
                            changed = true;
                            changed_watch = true;
                            invalidated |= event
                                .events()
                                .intersects(ReadFlags::DELETE_SELF | ReadFlags::IGNORED);
                        }
                        if event
                            .file_name()
                            .is_some_and(|entry| entry.to_bytes() == name.as_bytes())
                        {
                            // A new file is not a completed save until CLOSE_WRITE.
                            // A new ancestor directory must rearm the watch now.
                            changed |= !event.events().contains(ReadFlags::CREATE)
                                || event.events().contains(ReadFlags::ISDIR);
                        }
                    }
                    // Drain this buffer, then yield to other compositor sources.
                    if reader.is_buffer_empty() {
                        break;
                    }
                }
            }
        }
        if changed {
            let generation = self.reload();
            callback(Event::Requested(generation), &mut ())?;
            if let Err(error) = self.rearm(changed_watch, invalidated) {
                watch_error = Some(error);
            }
        }
        let mut action = PostAction::Continue;
        if let Some(error) = watch_error {
            self.watching = false;
            callback(Event::WatchFailed(error), &mut ())?;
            action = PostAction::Reregister;
        }
        let generation = self.generation;
        let mut result = Ok(());
        let mut closed = false;
        let preparing = &mut self.preparing;
        let checks = &mut self.checks;
        let path = self.selection.path.clone();
        let reloading = &mut self.reloading;
        self.results
            .as_mut()
            .unwrap()
            .process_events(readiness, token, |event, _| match event {
                channel::Event::Msg(Prepared::Reload(prepared, settings))
                    if prepared == generation =>
                {
                    *preparing = false;
                    if let Err(error) = callback(
                        Event::Prepared {
                            candidate: prepared,
                            path: path.clone(),
                            result: Box::new(settings),
                        },
                        &mut (),
                    ) {
                        result = Err(error);
                    }
                }
                channel::Event::Msg(Prepared::ControlReload(prepared, settings)) => {
                    assert!(reloading.remove(&prepared));
                    if prepared == generation {
                        *preparing = false;
                        if let Err(error) = callback(
                            Event::Prepared {
                                candidate: prepared,
                                path: path.clone(),
                                result: Box::new(settings.map(Some)),
                            },
                            &mut (),
                        ) {
                            result = Err(error);
                        }
                    }
                }
                channel::Event::Msg(Prepared::Retired(prepared)) => {
                    assert!(reloading.remove(&prepared));
                }
                channel::Event::Msg(Prepared::Checked(id, checked)) => {
                    if let Err(error) = checks.remove(&id).unwrap().respond(
                        checked
                            .map(|()| json!({"valid":true}))
                            .map_err(crate::control::invalid_configuration),
                    ) {
                        result = Err(error);
                    }
                }
                channel::Event::Closed => {
                    closed = true;
                }
                _ => (),
            })
            .map_err(io::Error::other)?;
        result?;
        if closed {
            self.preparing = false;
            callback(
                Event::WorkerStopped(io::Error::other("configuration preparation worker stopped")),
                &mut (),
            )?;
            return Ok(PostAction::Remove);
        }
        Ok(action)
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        if self.watching {
            self.watcher.register(poll, tokens)?;
        }
        self.results.as_mut().unwrap().register(poll, tokens)
    }
    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        if self.watching {
            self.watcher.reregister(poll, tokens)?;
        } else {
            self.watcher.unregister(poll)?;
        }
        self.results.as_mut().unwrap().reregister(poll, tokens)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        if self.watching {
            self.watcher.unregister(poll)?;
        }
        self.results.as_mut().unwrap().unregister(poll)
    }
}

impl Drop for ReloadSource {
    fn drop(&mut self) {
        let (lock, wake) = &*self.request;
        lock.lock().unwrap().stopping = true;
        wake.notify_one();
        // Unblock a producer before joining it, including when a result was never dispatched.
        self.results.take();
        if self.worker.take().unwrap().join().is_err() {
            log::error!("Configuration preparation worker panicked");
        }
    }
}

#[cfg(test)]
mod tests;
