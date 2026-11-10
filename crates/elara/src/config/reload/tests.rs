use super::*;
use calloop::{Dispatcher, EventLoop};
use std::{
    fs,
    io::Write,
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
        ReloadSource::new(FileSelection { path, explicit }).unwrap(),
        |event, _, state: &mut State| {
            match event {
                Event::Prepared(_, Ok(Some(settings))) => {
                    state.accepted.push(settings.steps.fine);
                    state.active = settings;
                }
                Event::Prepared(_, Ok(None)) => (),
                Event::Prepared(_, Err(_)) => state.errors += 1,
                Event::WatchFailed(error) | Event::WorkerStopped(error) => {
                    panic!("watch stopped: {error}")
                }
                Event::Requested(_) => state.requests += 1,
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
fn creating_and_replacing_the_configuration_directory_rearms_the_watch() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("config/elara");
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
    let parent = directory.path().join("config/elara");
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
