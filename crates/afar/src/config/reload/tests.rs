use super::*;
use calloop::{Dispatcher, EventLoop};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

struct State {
    active: Settings,
    accepted: Vec<i32>,
    errors: usize,
    requests: usize,
}

fn install(
    path: PathBuf,
    explicit: bool,
) -> (
    EventLoop<'static, State>,
    Dispatcher<'static, ReloadSource, State>,
    State,
) {
    let loop_ = EventLoop::try_new().unwrap();
    let source = Dispatcher::new(
        ReloadSource::new(FileSelection {
            path,
            watch: true,
            explicit,
        })
        .unwrap(),
        |event, _, state: &mut State| {
            match event {
                Event::Prepared { result, .. } => match *result {
                    Ok(Some(settings)) => {
                        state.accepted.push(settings.steps.fine);
                        state.active = settings;
                    }
                    Ok(None) => (),
                    Err(_) => state.errors += 1,
                },
                Event::WatchFailed(error) | Event::WorkerStopped(error) => {
                    panic!("watch stopped: {error}")
                }
                Event::Requested(_) => state.requests += 1,
                Event::Validate(_) => (),
            }
            Ok(())
        },
    );
    loop_.handle().register_dispatcher(source.clone()).unwrap();
    (
        loop_,
        source,
        State {
            active: Settings::defaults(),
            accepted: Vec::new(),
            errors: 0,
            requests: 0,
        },
    )
}

fn until(loop_: &mut EventLoop<'static, State>, state: &mut State, ready: impl Fn(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(
            Instant::now() < deadline,
            "configuration condition timed out: accepted={:?}, errors={}",
            state.accepted,
            state.errors
        );
        loop_
            .dispatch(Some(Duration::from_millis(100)), state)
            .unwrap();
    }
}

fn configuration(fine: i32) -> String {
    format!("keyboard {{ operation {{ fine-step {fine}; }} }}")
}

fn observe(loop_: &mut EventLoop<'static, State>, state: &mut State) {
    let deadline = Instant::now() + Duration::from_millis(100);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        loop_.dispatch(Some(remaining), state).unwrap();
    }
}

#[test]
fn recreating_a_file_does_not_reload_its_valid_prefix_before_the_writer_closes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    fs::write(&path, configuration(3)).unwrap();
    let (mut loop_, _source, mut state) = install(path.clone(), true);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);
    fs::remove_file(&path).unwrap();
    until(&mut loop_, &mut state, |state| state.errors > 0);
    let requests = state.requests;
    let mut writer = fs::File::create(&path).unwrap();
    writer.write_all(configuration(4).as_bytes()).unwrap();
    // CREATE is already queued, but the writer still owns an incomplete save.
    loop_.dispatch(Some(Duration::ZERO), &mut state).unwrap();
    assert_eq!(
        state.requests, requests,
        "opening a replacement file requested a reload before CLOSE_WRITE"
    );
    assert_eq!(state.active.steps.fine, 3);
    writer
        .write_all(b"\npointer { edge-threshold 12; }\n")
        .unwrap();
    drop(writer);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 4);
    assert_eq!(state.active.pointer.edge_threshold, 12);
}

#[test]
fn renamed_saves_invalid_replacements_and_deletion_preserve_the_last_valid_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    fs::write(&path, configuration(2)).unwrap();
    let (mut loop_, source, mut state) = install(path.clone(), true);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 2);
    let replacement = directory.path().join("save.tmp");
    fs::write(&replacement, configuration(3)).unwrap();
    fs::rename(&replacement, &path).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);
    fs::write(&path, "pointer { edge-threshold -1; }").unwrap();
    until(&mut loop_, &mut state, |state| state.errors >= 1);
    assert_eq!(state.active.steps.fine, 3);
    let errors = state.errors;
    fs::remove_file(&path).unwrap();
    until(&mut loop_, &mut state, |state| state.errors > errors);
    assert_eq!(state.active.steps.fine, 3);
    fs::write(&path, configuration(4)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 4);
    let accepted = state.accepted.len();
    source.as_source_mut().reload();
    until(&mut loop_, &mut state, |state| {
        state.accepted.len() > accepted
    });
    assert_eq!(state.active.steps.fine, 4);
}

#[test]
fn a_readable_configuration_starts_and_reloads_when_the_directory_watch_is_denied() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("config");
    fs::create_dir(&parent).unwrap();
    let path = parent.join("afar.kdl");
    fs::write(&path, configuration(3)).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o300)).unwrap();

    let fd = inotify::init(CreateFlags::CLOEXEC).unwrap();
    assert_eq!(
        add_watch(&fd, &parent).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let (mut loop_, source, mut state) = install(path.clone(), true);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);

    fs::write(&path, configuration(4)).unwrap();
    source.as_source_mut().control_reload().unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 4);
    assert_eq!(state.errors, 0);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn creating_and_replacing_the_configuration_directory_rearms_the_watch() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("config/afar");
    let path = parent.join("config.kdl");
    let (mut loop_, _source, mut state) = install(path.clone(), true);
    until(&mut loop_, &mut state, |state| state.errors > 0);
    fs::create_dir_all(&parent).unwrap();
    fs::write(&path, configuration(3)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);
    fs::rename(&parent, directory.path().join("old")).unwrap();
    fs::create_dir(&parent).unwrap();
    fs::write(&path, configuration(4)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 4);
    fs::write(&path, configuration(5)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 5);
}

#[test]
fn an_absent_default_file_stays_optional_when_its_ancestors_are_created() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("config/afar");
    let path = parent.join("config.kdl");
    let (mut loop_, source, mut state) = install(path.clone(), false);
    for ancestor in [directory.path().join("config"), parent] {
        let requests = state.requests;
        fs::create_dir(ancestor).unwrap();
        until(&mut loop_, &mut state, |state| state.requests > requests);
        observe(&mut loop_, &mut state);
        assert_eq!(state.errors, 0, "the optional file has never existed");
        assert!(
            !source.as_source_ref().preparing(),
            "absent optional file retained a pending candidate"
        );
    }
    fs::write(&path, configuration(3)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);
    let requests = state.requests;
    fs::remove_file(&path).unwrap();
    until(&mut loop_, &mut state, |state| state.requests > requests);
    observe(&mut loop_, &mut state);
    assert_eq!(state.errors, 0);
    assert_eq!(state.active.steps.fine, 3);
    fs::write(&path, configuration(4)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 4);
}

#[test]
fn queued_worker_results_cannot_overtake_observed_file_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    fs::write(&path, configuration(2)).unwrap();
    let (mut loop_, _source, mut state) = install(path.clone(), true);
    // Several saves precede the first dispatch. Whichever descriptor wakes the
    // source first, file invalidation must precede admitting a prepared result.
    for fine in 3..=18 {
        fs::write(&path, configuration(fine)).unwrap();
    }
    until(&mut loop_, &mut state, |state| {
        state.active.steps.fine == 18
    });
    assert!(
        state.accepted.iter().all(|fine| *fine == 18),
        "an older preparation was admitted: {:?}",
        state.accepted
    );
    fs::write(&path, configuration(19)).unwrap();
    until(&mut loop_, &mut state, |state| {
        state.active.steps.fine == 19
    });
}

#[test]
fn control_checks_are_required_read_only_bounded_and_release_capacity_after_completion() {
    use afar_control::{Client, ClientError, Endpoint, Responder, Source, Value};
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixStream,
        thread,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    let (mut loop_, reload, mut state) = install(path.clone(), false);
    observe(&mut loop_, &mut state);
    let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
    let socket = endpoint.path().to_owned();
    let worker = reload.clone();
    let mut batch: Vec<Responder> = Vec::new();
    loop_
        .handle()
        .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
            if incoming.request.method == "batch" {
                batch.push(incoming.responder);
                if batch.len() == 9 {
                    for (index, responder) in batch.drain(..).enumerate() {
                        if index == 8 {
                            let mut source = worker.as_source_mut();
                            let before = source.generation();
                            let error = source.control_reload().unwrap_err();
                            assert_eq!(source.generation(), before);
                            responder.respond(Err(error))?;
                        } else {
                            worker.as_source_mut().check(responder)?;
                        }
                    }
                }
                Ok(())
            } else {
                worker.as_source_mut().check(incoming.responder)
            }
        })
        .unwrap();
    fn check(
        loop_: &mut EventLoop<'static, State>,
        state: &mut State,
        socket: &std::path::Path,
    ) -> Result<Value, ClientError> {
        let socket = socket.to_owned();
        let worker = thread::spawn(move || {
            Client::connect(&socket)
                .unwrap()
                .call("config.check", json!({}))
        });
        until(loop_, state, |_| worker.is_finished());
        worker.join().unwrap()
    }
    let generation = reload.as_source_ref().generation();
    let accepted = state.accepted.len();
    let missing = check(&mut loop_, &mut state, &socket).unwrap_err();
    assert!(
        matches!(missing, ClientError::Server(error) if error.code == "invalid_config" && *error.data.as_ref().unwrap() == json!({"path":path,"line":1,"column":1}))
    );
    assert_eq!(reload.as_source_ref().generation(), generation);
    assert_eq!(state.accepted.len(), accepted);
    fs::write(&path, configuration(7)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 7);
    let generation = reload.as_source_ref().generation();
    let accepted = state.accepted.len();
    assert_eq!(
        check(&mut loop_, &mut state, &socket).unwrap(),
        json!({"valid":true})
    );
    assert_eq!(reload.as_source_ref().generation(), generation);
    assert_eq!(state.accepted.len(), accepted);
    for _ in 0..2 {
        let socket = socket.clone();
        let reader = thread::spawn(move || {
            let mut peer = BufReader::new(UnixStream::connect(socket).unwrap());
            peer.get_mut()
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            for id in 0..9 {
                writeln!(
                    peer.get_mut(),
                    "{}",
                    json!({"v":1,"id":id.to_string(),"method":"batch","params":{}})
                )
                .unwrap();
            }
            let mut replies = Vec::new();
            for _ in 0..9 {
                let mut line = String::new();
                peer.read_line(&mut line).unwrap();
                replies.push(line.parse::<Value>().unwrap());
            }
            replies
        });
        until(&mut loop_, &mut state, |_| reader.is_finished());
        let replies = reader.join().unwrap();
        assert_eq!(
            replies
                .iter()
                .filter(|reply| reply["result"] == json!({"valid":true}))
                .count(),
            8
        );
        assert_eq!(
            replies
                .iter()
                .filter(|reply| reply["error"]["code"] == "resource_limit")
                .count(),
            1
        );
        assert_eq!(reload.as_source_ref().generation(), generation);
    }
    let errors = state.errors;
    fs::write(&path, "pointer { edge-threshold -1; }").unwrap();
    until(&mut loop_, &mut state, |state| state.errors > errors);
    let generation = reload.as_source_ref().generation();
    let invalid = check(&mut loop_, &mut state, &socket).unwrap_err();
    assert!(
        matches!(invalid, ClientError::Server(error) if error.code == "invalid_config" && error.data.as_ref().unwrap()["path"] == path.to_string_lossy().as_ref())
    );
    assert_eq!(reload.as_source_ref().generation(), generation);
    assert_eq!(state.active.steps.fine, 7);
}

#[test]
fn superseded_control_work_releases_capacity_and_cannot_overwrite_a_newer_watcher_candidate() {
    use std::io::{Seek, SeekFrom};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    fs::write(&path, configuration(2)).unwrap();
    let (mut loop_, source, mut state) = install(path.clone(), true);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 2);
    let mut writer = fs::File::options()
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    writer.write_all(configuration(3).as_bytes()).unwrap();
    let mut candidates = Vec::new();
    for _ in 0..8 {
        candidates.push(source.as_source_mut().control_reload().unwrap());
    }
    let last = *candidates.last().unwrap();
    assert_eq!(
        source.as_source_mut().control_reload().unwrap_err().code,
        "resource_limit"
    );
    assert_eq!(source.as_source_ref().generation(), last);
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.write_all(configuration(4).as_bytes()).unwrap();
    let watcher = source.as_source_mut().reload();
    assert!(watcher > last);
    until(&mut loop_, &mut state, |_| {
        !source.as_source_ref().preparing() && source.as_source_ref().reloading.is_empty()
    });
    assert_eq!(state.accepted, [2, 4]);
    source.as_source_mut().control_reload().unwrap();
    until(&mut loop_, &mut state, |state| state.accepted.len() == 3);
    assert_eq!(state.accepted, [2, 4, 4]);
    drop(writer);
}

#[test]
fn included_files_and_optional_overrides_trigger_atomic_hot_reload() {
    let directory = tempfile::tempdir().unwrap();
    let sub = directory.path().join("conf.d");
    fs::create_dir(&sub).unwrap();
    let included = sub.join("steps.kdl");
    let optional = directory.path().join("local.kdl");
    let root = directory.path().join("config.kdl");

    fs::write(&included, configuration(3)).unwrap();
    fs::write(
        &root,
        r#"
        include "conf.d/steps.kdl"
        include "local.kdl" optional=#true
        "#,
    )
    .unwrap();

    let (mut loop_, _source, mut state) = install(root, true);
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 3);

    // Editing an included file in a subdirectory triggers hot reload automatically.
    fs::write(&included, configuration(6)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 6);

    // An invalid edit in the included file keeps the last valid configuration intact.
    let errors_before = state.errors;
    fs::write(&included, "pointer { edge-threshold -1; }").unwrap();
    until(&mut loop_, &mut state, |state| state.errors > errors_before);
    assert_eq!(state.active.steps.fine, 6);

    // Fixing the included file recovers cleanly.
    fs::write(&included, configuration(8)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 8);

    // Creating a previously missing `optional=#true` file triggers reload and overrides cleanly.
    fs::write(&optional, configuration(11)).unwrap();
    until(&mut loop_, &mut state, |state| state.active.steps.fine == 11);
}
