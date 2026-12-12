use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::OsString,
    io,
    mem::MaybeUninit,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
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
    Apply(u64, String, bool),
    Save(u64, Settings),
    VerifySave(u64, Settings),
    Read(u64, Option<RuntimeDocument>),
}

type RuntimeDocument = (Settings, Vec<(String, f64)>);
enum Prepared {
    Reload(u64, Preparation, Vec<PathBuf>),
    ControlReload(u64, Result<Settings, Error>, Vec<PathBuf>),
    Retired(u64),
    Checked(u64, Result<(), Error>),
    Apply(u64, Result<Settings, Error>, Vec<PathBuf>, bool),
    Saved(u64, Result<Option<Settings>, Error>),
    Verified(u64, Preparation),
    Read(u64, Result<String, Error>),
}

pub(crate) enum Event {
    Requested(u64),
    Prepared {
        candidate: u64,
        path: PathBuf,
        result: Box<Preparation>,
    },
    Validate(Box<Settings>),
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

struct DirectoryWatch {
    source: Generic<OwnedFd>,
    watches: HashMap<i32, HashSet<OsString>>,
    by_directory: HashMap<PathBuf, i32>,
}

impl DirectoryWatch {
    fn open(selection: &FileSelection) -> io::Result<Option<Self>> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let (directory, name) = watch_target_for(&selection.path)?;
        match add_watch(&fd, &directory) {
            Ok(descriptor) => {
                let mut names = HashSet::new();
                names.insert(name);
                let mut watches = HashMap::new();
                watches.insert(descriptor, names);
                let mut by_directory = HashMap::new();
                by_directory.insert(directory, descriptor);
                Ok(Some(Self {
                    source: Generic::new(fd, Interest::READ, Mode::Level),
                    watches,
                    by_directory,
                }))
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                log::warn!(
                    "Cannot watch configuration directory {}: {error}; explicit reload remains available",
                    directory.display()
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn sync(
        &mut self,
        root: &Path,
        extra: &[PathBuf],
        force_rearm: bool,
        invalidated: &HashSet<i32>,
    ) -> io::Result<()> {
        let mut desired: BTreeMap<PathBuf, (HashSet<OsString>, bool)> = BTreeMap::new();
        let (root_dir, root_name) = watch_target_for(root)?;
        desired
            .entry(root_dir)
            .or_insert_with(|| (HashSet::new(), true))
            .0
            .insert(root_name);
        for path in extra {
            match watch_target_for(path) {
                Ok((dir, name)) => {
                    desired
                        .entry(dir)
                        .or_insert_with(|| (HashSet::new(), false))
                        .0
                        .insert(name);
                }
                Err(error) => {
                    log::warn!(
                        "Cannot resolve watch target for included configuration {}: {error}",
                        path.display()
                    );
                }
            }
        }
        let fd = self.source.get_ref();
        let stale: Vec<(PathBuf, i32)> = self
            .by_directory
            .iter()
            .filter(|(dir, _)| !desired.contains_key(*dir))
            .map(|(dir, &wd)| (dir.clone(), wd))
            .collect();
        for (dir, wd) in stale {
            self.by_directory.remove(&dir);
            self.watches.remove(&wd);
            if !invalidated.contains(&wd) {
                let _ = inotify::remove_watch(fd, wd);
            }
        }
        for (dir, (names, is_root)) in desired {
            if let Some(&wd) = self.by_directory.get(&dir) {
                if force_rearm || invalidated.contains(&wd) {
                    self.watches.remove(&wd);
                    self.by_directory.remove(&dir);
                    if !invalidated.contains(&wd) {
                        let _ = inotify::remove_watch(fd, wd);
                    }
                    match add_watch(fd, &dir) {
                        Ok(next_wd) => {
                            self.by_directory.insert(dir, next_wd);
                            self.watches.insert(next_wd, names);
                        }
                        Err(error)
                            if !is_root && error.kind() == io::ErrorKind::PermissionDenied =>
                        {
                            log::warn!(
                                "Cannot watch included configuration directory {}: {error}",
                                dir.display()
                            );
                        }
                        Err(error) => return Err(error),
                    }
                } else if let Some(entry) = self.watches.get_mut(&wd) {
                    *entry = names;
                }
            } else {
                match add_watch(fd, &dir) {
                    Ok(wd) => {
                        self.by_directory.insert(dir, wd);
                        self.watches.insert(wd, names);
                    }
                    Err(error) if !is_root && error.kind() == io::ErrorKind::PermissionDenied => {
                        log::warn!(
                            "Cannot watch included configuration directory {}: {error}",
                            dir.display()
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    fn suspend_all(&mut self) -> io::Result<()> {
        let fd = self.source.get_ref();
        let wds: Vec<i32> = self.watches.keys().copied().collect();
        self.watches.clear();
        self.by_directory.clear();
        for wd in wds {
            inotify::remove_watch(fd, wd)?;
        }
        Ok(())
    }
}

/// One bounded preparation worker and an optional directory watch. Only this
/// source admits generations.
pub(crate) struct ReloadSource {
    watcher: Option<DirectoryWatch>,
    results: Option<Channel<Prepared>>,
    checks: HashMap<u64, Responder>,
    next_check: u64,
    reads: HashMap<u64, (Responder, u64)>,
    suspended: Option<u64>,
    reloading: HashSet<u64>,
    included_paths: Vec<PathBuf>,
    request: Arc<(Mutex<Request>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    selection: FileSelection,
    watching: bool,
    generation: u64,
    preparing: bool,
}

impl ReloadSource {
    pub fn new(selection: FileSelection) -> io::Result<Self> {
        let watcher = if selection.watch {
            DirectoryWatch::open(&selection)?
        } else {
            None
        };
        let watching = watcher.is_some();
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
                        Work::Watch(generation) => {
                            let (settings, watched) = file.load_with_watched();
                            Prepared::Reload(generation, settings, watched)
                        }
                        Work::Reload(generation) => {
                            let current = work.0.lock().unwrap().generation;
                            if current != generation {
                                Prepared::Retired(generation)
                            } else {
                                let (settings, watched) = file.load_required_with_watched();
                                Prepared::ControlReload(generation, settings, watched)
                            }
                        }
                        Work::Check(id) => Prepared::Checked(id, file.check()),
                        Work::Apply(generation, source, persist) => {
                            let (settings, watched) =
                                Settings::parse_with_watched(&file.path, &source);
                            Prepared::Apply(generation, settings, watched, persist)
                        }
                        Work::Save(generation, settings) => {
                            let result = if work.0.lock().unwrap().generation != generation {
                                Ok(None)
                            } else {
                                file.save(generation, settings.source())
                                    .map(|()| Some(settings))
                                    .map_err(|error| {
                                        super::error(&file.path, "", 0, error.to_string())
                                    })
                            };
                            Prepared::Saved(generation, result)
                        }
                        Work::VerifySave(generation, settings) => {
                            let result = file
                                .read_source()
                                .map(|source| (source == settings.source()).then_some(settings))
                                .map_err(|error| {
                                    super::error(&file.path, "", 0, error.to_string())
                                });
                            Prepared::Verified(generation, result)
                        }
                        Work::Read(id, runtime) => {
                            let result = match runtime {
                                Some((settings, output)) => Ok(settings.document(output)),
                                None => file.read_source().map_err(|error| {
                                    super::error(&file.path, "", 0, error.to_string())
                                }),
                            };
                            Prepared::Read(id, result)
                        }
                    };
                    if sender.send(result).is_err() {
                        return;
                    }
                }
            })?;
        let mut source = Self {
            watcher,
            results: Some(receiver),
            checks: HashMap::new(),
            next_check: 0,
            reads: HashMap::new(),
            suspended: None,
            reloading: HashSet::new(),
            included_paths: Vec::new(),
            request,
            worker: Some(worker),
            selection,
            watching,
            generation: 0,
            preparing: false,
        };
        if source.selection.watch {
            // Close the load/watch startup race without blocking input dispatch.
            source.reload();
        }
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
        self.mutation_capacity()?;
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

    fn mutation_capacity(&self) -> Result<(), Failure> {
        self.control_capacity()?;
        if self.suspended.is_some() {
            return Err(Failure::new(
                "resource_limit",
                "A configuration file commit is in progress",
            ));
        }
        Ok(())
    }

    fn enqueue(&self, job: Work) {
        let (lock, wake) = &*self.request;
        lock.lock().unwrap().controls.push_back(job);
        wake.notify_one();
    }

    pub fn apply(&mut self, source: String, persist: bool) -> Result<u64, Failure> {
        self.mutation_capacity()?;
        let candidate = self.advance();
        self.reloading.insert(candidate);
        let (lock, wake) = &*self.request;
        let mut request = lock.lock().unwrap();
        request.generation = candidate;
        request.latest = None;
        request
            .controls
            .push_back(Work::Apply(candidate, source, persist));
        wake.notify_one();
        Ok(candidate)
    }

    pub fn get(
        &mut self,
        responder: Responder,
        revision: u64,
        runtime: Option<RuntimeDocument>,
    ) -> io::Result<()> {
        if let Err(error) = self.control_capacity() {
            return responder.respond(Err(error));
        }
        self.next_check = self
            .next_check
            .checked_add(1)
            .expect("configuration query counter exhausted");
        let id = self.next_check;
        self.reads.insert(id, (responder, revision));
        self.enqueue(Work::Read(id, runtime));
        Ok(())
    }

    fn control_capacity(&self) -> Result<(), Failure> {
        if self.checks.len() + self.reads.len() + self.reloading.len() == CONTROL_WORK_LIMIT {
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

    pub fn save_source(&mut self, source: &str) -> io::Result<()> {
        let candidate = self.advance();
        self.selection.save(candidate, source)
    }

    pub fn preparing(&self) -> bool {
        self.preparing
    }

    fn complete<F>(
        &mut self,
        generation: u64,
        result: Preparation,
        callback: &mut F,
    ) -> io::Result<()>
    where
        F: FnMut(Event, &mut Option<afar_core::wayland::OutputScaleError>) -> io::Result<()>,
    {
        assert!(self.reloading.remove(&generation));
        if generation == self.generation {
            self.preparing = false;
            callback(
                Event::Prepared {
                    candidate: generation,
                    path: self.selection.path.clone(),
                    result: Box::new(result),
                },
                &mut None,
            )?;
        }
        Ok(())
    }

    fn rearm(&mut self, force_rearm: bool, invalidated: &HashSet<i32>) -> io::Result<()> {
        let watcher = self.watcher.as_mut().expect("active configuration watch");
        watcher.sync(
            &self.selection.path,
            &self.included_paths,
            force_rearm,
            invalidated,
        )
    }

    fn update_included_paths(&mut self, watched: Vec<PathBuf>) -> io::Result<()> {
        if self.included_paths == watched {
            return Ok(());
        }
        self.included_paths = watched;
        if self.watching && self.suspended.is_none() && self.watcher.is_some() {
            self.rearm(false, &HashSet::new())?;
        }
        Ok(())
    }
}

fn watch_target_for(path: &Path) -> io::Result<(PathBuf, OsString)> {
    let mut target = path.to_path_buf();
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
    type Metadata = Option<afar_core::wayland::OutputScaleError>;
    type Ret = io::Result<()>;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Event, &mut Self::Metadata) -> io::Result<()>,
    {
        let mut changed = false;
        let mut invalidated = HashSet::new();
        let mut changed_watch = false;
        let mut watch_error = None;
        if self.watching
            && let Some(watcher) = &self.watcher
        {
            // Observe queued file changes before admitting a ready worker result,
            // regardless of which of the source's descriptors woke this turn.
            {
                let mut storage = [MaybeUninit::uninit(); 65536];
                let mut reader = inotify::Reader::new(watcher.source.get_ref(), &mut storage);
                loop {
                    let event = match reader.next() {
                        Ok(event) => event,
                        Err(rustix::io::Errno::AGAIN) => break,
                        Err(error) => {
                            watch_error = Some(io::Error::from(error));
                            break;
                        }
                    };
                    if event.events().contains(ReadFlags::QUEUE_OVERFLOW)
                        && self.suspended.is_none()
                    {
                        changed = true;
                    }
                    if self.suspended.is_none()
                        && let Some(entry) = watcher.watches.get(&event.wd())
                    {
                        if event.events().intersects(
                            ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED,
                        ) {
                            changed = true;
                            changed_watch = true;
                            if event
                                .events()
                                .intersects(ReadFlags::DELETE_SELF | ReadFlags::IGNORED)
                            {
                                invalidated.insert(event.wd());
                            }
                        }
                        if event.file_name().is_some_and(|file_name| {
                            entry
                                .iter()
                                .any(|name| file_name.to_bytes() == name.as_bytes())
                        }) {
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
            callback(Event::Requested(generation), &mut None)?;
            if let Err(error) = self.rearm(changed_watch, &invalidated) {
                watch_error = Some(error);
            }
        }
        let mut action = PostAction::Continue;
        if let Some(error) = watch_error {
            self.watching = false;
            callback(Event::WatchFailed(error), &mut None)?;
            action = PostAction::Reregister;
        }
        let mut ready = Vec::new();
        self.results
            .as_mut()
            .unwrap()
            .process_events(readiness, token, |event, _| ready.push(event))
            .map_err(io::Error::other)?;
        let mut closed = false;
        for event in ready {
            match event {
                channel::Event::Msg(Prepared::Reload(generation, settings, watched)) => {
                    if generation == self.generation {
                        if let Err(error) = self.update_included_paths(watched) {
                            self.watching = false;
                            callback(Event::WatchFailed(error), &mut None)?;
                            action = PostAction::Reregister;
                        }
                        self.preparing = false;
                        callback(
                            Event::Prepared {
                                candidate: generation,
                                path: self.selection.path.clone(),
                                result: Box::new(settings),
                            },
                            &mut None,
                        )?;
                    }
                }
                channel::Event::Msg(Prepared::ControlReload(generation, settings, watched)) => {
                    if generation == self.generation
                        && let Err(error) = self.update_included_paths(watched)
                    {
                        self.watching = false;
                        callback(Event::WatchFailed(error), &mut None)?;
                        action = PostAction::Reregister;
                    }
                    self.complete(generation, settings.map(Some), &mut callback)?;
                }
                channel::Event::Msg(Prepared::Apply(generation, settings, watched, persist)) => {
                    if generation != self.generation {
                        assert!(self.reloading.remove(&generation));
                        continue;
                    }
                    match settings {
                        Ok(settings) if persist => {
                            let mut rejection = None;
                            callback(Event::Validate(Box::new(settings.clone())), &mut rejection)?;
                            if let Some(error) = rejection {
                                self.complete(
                                    generation,
                                    Err(super::error(
                                        &self.selection.path,
                                        "",
                                        0,
                                        error.to_string(),
                                    )),
                                    &mut callback,
                                )?;
                            } else {
                                let detach = match self.watcher.as_mut().filter(|_| self.watching) {
                                    Some(watcher) => watcher.suspend_all(),
                                    None => Ok(()),
                                };
                                match detach {
                                    Ok(()) => {
                                        self.included_paths = watched;
                                        self.suspended = Some(generation);
                                        self.enqueue(Work::Save(generation, settings));
                                    }
                                    Err(error) => self.complete(
                                        generation,
                                        Err(super::error(
                                            &self.selection.path,
                                            "",
                                            0,
                                            error.to_string(),
                                        )),
                                        &mut callback,
                                    )?,
                                }
                            }
                        }
                        result => {
                            if let Err(error) = self.update_included_paths(watched) {
                                self.watching = false;
                                callback(Event::WatchFailed(error), &mut None)?;
                                action = PostAction::Reregister;
                            }
                            self.complete(generation, result.map(Some), &mut callback)?;
                        }
                    }
                }
                channel::Event::Msg(Prepared::Saved(generation, result)) => {
                    assert_eq!(self.suspended.take(), Some(generation));
                    if self.watching
                        && let Err(error) = self.rearm(true, &HashSet::new())
                    {
                        self.watching = false;
                        callback(Event::WatchFailed(error), &mut None)?;
                        action = PostAction::Reregister;
                    }
                    if generation != self.generation {
                        self.complete(generation, result, &mut callback)?;
                        // A signal-triggered read may have completed while the watch
                        // was detached. Sample the selected file again after rearming.
                        let candidate = self.reload();
                        callback(Event::Requested(candidate), &mut None)?;
                        continue;
                    }
                    match result {
                        Ok(Some(settings)) => {
                            // Re-read after restoring the watch to close the save/watch gap.
                            self.enqueue(Work::VerifySave(generation, settings));
                        }
                        result => self.complete(generation, result, &mut callback)?,
                    }
                }
                channel::Event::Msg(Prepared::Verified(generation, Ok(None)))
                    if generation == self.generation =>
                {
                    assert!(self.reloading.remove(&generation));
                    let candidate = self.reload();
                    callback(Event::Requested(candidate), &mut None)?;
                }
                channel::Event::Msg(Prepared::Verified(generation, result)) => {
                    self.complete(generation, result, &mut callback)?;
                }
                channel::Event::Msg(Prepared::Retired(generation)) => {
                    assert!(self.reloading.remove(&generation));
                }
                channel::Event::Msg(Prepared::Checked(id, result)) => {
                    self.checks.remove(&id).unwrap().respond(
                        result
                            .map(|()| json!({"valid":true}))
                            .map_err(crate::control::invalid_configuration),
                    )?;
                }
                channel::Event::Msg(Prepared::Read(id, result)) => {
                    let (responder, revision) = self.reads.remove(&id).unwrap();
                    responder.respond(result.map(|source| json!({"path":self.selection.path.to_string_lossy(),"kdl":source,"configuration_revision":revision.to_string()})).map_err(crate::control::invalid_configuration))?;
                }
                channel::Event::Closed => closed = true,
            }
        }
        if closed {
            self.preparing = false;
            callback(
                Event::WorkerStopped(io::Error::other("configuration preparation worker stopped")),
                &mut None,
            )?;
            return Ok(PostAction::Remove);
        }
        Ok(action)
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        if let Some(watcher) = &mut self.watcher {
            watcher.source.register(poll, tokens)?;
        }
        self.results.as_mut().unwrap().register(poll, tokens)
    }
    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        if self.watching {
            if let Some(watcher) = &mut self.watcher {
                watcher.source.reregister(poll, tokens)?;
            }
        } else if let Some(mut watcher) = self.watcher.take() {
            watcher.source.unregister(poll)?;
        }
        self.results.as_mut().unwrap().reregister(poll, tokens)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        if let Some(watcher) = &mut self.watcher {
            watcher.source.unregister(poll)?;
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
