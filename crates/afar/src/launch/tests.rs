use super::*;
use afar_core::wayland::WaylandServer;
use calloop::{
    Dispatcher, EventLoop,
    signals::{Signal, Signals},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{WaitOptions, waitpid},
};
use std::{fs, os::unix::net::UnixListener, time::Duration};

struct Results {
    count: usize,
    failures: Vec<io::ErrorKind>,
    exit: Option<OwnedFd>,
    pid: Option<Pid>,
}

#[test]
fn spawn_preserves_literal_arguments_session_environment_signals_and_reaps_exited_children() {
    let directory = tempfile::tempdir().unwrap();
    let wayland = directory.path().join("current wayland");
    let control = directory.path().join("current control");
    let listener = UnixListener::bind(&wayland).unwrap();
    listener.set_nonblocking(true).unwrap();
    let _signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP]).unwrap();
    let launcher = Launcher::new(wayland.clone(), control.clone()).unwrap();
    let program = directory.path().join("python runner");
    std::os::unix::fs::symlink("/usr/bin/python3", &program).unwrap();
    let output = directory.path().join("child environment.json");
    let literal = format!(
        "$(touch {})",
        directory.path().join("must-not-exist").display()
    );
    let script = r#"import sys,os,json,socket,signal
s=socket.socket(socket.AF_UNIX);s.connect(os.environ['WAYLAND_DISPLAY']);s.sendall(b'current-session');s.close()
with open(sys.argv[1],'w') as f:json.dump({'argv':sys.argv[2:],'wayland':os.getenv('WAYLAND_DISPLAY'),'control':os.getenv('AFAR_CONTROL_SOCKET'),'display':os.getenv('DISPLAY'),'authority':os.getenv('XAUTHORITY'),'fd':os.getenv('WAYLAND_SOCKET'),'type':os.getenv('XDG_SESSION_TYPE'),'mask':[int(s) for s in signal.pthread_sigmask(signal.SIG_BLOCK,[])]},f)
"#;
    let argv = vec![
        program.to_str().unwrap().into(),
        "-c".into(),
        script.into(),
        output.to_str().unwrap().into(),
        "literal space".into(),
        literal.clone(),
        "--flag".into(),
        String::new(),
    ];
    let mut server = WaylandServer::new().unwrap();
    let observations =
        crate::control::Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut loop_ = EventLoop::<Results>::try_new().unwrap();
    let handle = loop_.handle();
    let watcher = handle.clone();
    let launcher = Dispatcher::new(
        launcher,
        move |event: Completion, _, state: &mut Results| {
            state.count += 1;
            match &event.result {
                Ok(process) => {
                    state.pid = Some(process.pid);
                    state.exit = Some(process.exit.try_clone()?);
                }
                Err(error) => state.failures.push(error.kind()),
            }
            complete(&watcher, event, &observations)
        },
    );
    handle.register_dispatcher(launcher.clone()).unwrap();
    launcher
        .as_source_mut()
        .queue(vec!["/afar/nonexistent-program".into()].into())
        .unwrap();
    launcher.as_source_mut().queue(argv.clone().into()).unwrap();
    let mut state = Results {
        count: 0,
        failures: Vec::new(),
        exit: None,
        pid: None,
    };
    while state.count < 2 {
        loop_.dispatch(Duration::from_secs(2), &mut state).unwrap();
    }
    assert_eq!(state.failures, [io::ErrorKind::NotFound]);
    let mut descriptors = [PollFd::new(state.exit.as_ref().unwrap(), PollFlags::IN)];
    assert_eq!(
        poll(
            &mut descriptors,
            Some(&Timespec {
                tv_sec: 2,
                tv_nsec: 0
            })
        )
        .unwrap(),
        1
    );
    loop_.dispatch(Duration::ZERO, &mut state).unwrap();
    assert!(
        matches!(
            waitpid(state.pid, WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        ),
        "the session must reap its launched process after the pidfd becomes readable"
    );
    assert!(
        listener.accept().is_ok(),
        "the child must connect to the current Wayland endpoint"
    );
    let record: afar_control::Value = fs::read_to_string(&output).unwrap().parse().unwrap();
    assert_eq!(
        record["argv"],
        afar_control::json!(["literal space", literal, "--flag", ""])
    );
    assert_eq!(record["wayland"], wayland.to_str().unwrap());
    assert_eq!(record["control"], control.to_str().unwrap());
    assert!(record["display"].is_null() && record["authority"].is_null() && record["fd"].is_null());
    assert_eq!(record["type"], "wayland");
    assert!(
        !record["mask"]
            .as_array()
            .unwrap()
            .contains(&afar_control::json!(15))
    );
    assert!(
        !directory.path().join("must-not-exist").exists(),
        "shell substitution was executed"
    );

    let next = directory.path().join("xwayland.json");
    let mut argv = argv;
    argv[3] = next.to_str().unwrap().into();
    launcher
        .as_source_mut()
        .set_xwayland(Some((":88".into(), directory.path().join("authority"))))
        .unwrap();
    launcher.as_source_mut().queue(argv.into()).unwrap();
    launcher.as_source_mut().set_xwayland(None).unwrap();
    while state.count < 3 {
        loop_.dispatch(Duration::from_secs(2), &mut state).unwrap();
    }
    let mut descriptors = [PollFd::new(state.exit.as_ref().unwrap(), PollFlags::IN)];
    assert_eq!(
        poll(
            &mut descriptors,
            Some(&Timespec {
                tv_sec: 2,
                tv_nsec: 0
            })
        )
        .unwrap(),
        1
    );
    loop_.dispatch(Duration::ZERO, &mut state).unwrap();
    let record: afar_control::Value = fs::read_to_string(next).unwrap().parse().unwrap();
    assert_eq!(record["display"], ":88");
    assert_eq!(
        record["authority"],
        directory.path().join("authority").to_str().unwrap()
    );
}

#[test]
fn outstanding_launches_are_bounded_and_completion_releases_capacity_after_exec_failure() {
    let launcher = Launcher::new("/tmp/afar-wayland".into(), "/tmp/afar-control".into()).unwrap();
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let launcher = Dispatcher::new(launcher, |event: Completion, _, count: &mut usize| {
        assert_eq!(event.result.err().unwrap().kind(), io::ErrorKind::NotFound);
        *count += 1;
        Ok(())
    });
    loop_
        .handle()
        .register_dispatcher(launcher.clone())
        .unwrap();
    let argv: Arc<[String]> = vec!["/afar/nonexistent-program".into()].into();
    for _ in 0..REQUEST_LIMIT {
        launcher.as_source_mut().queue(argv.clone()).unwrap();
    }
    assert_eq!(
        launcher
            .as_source_mut()
            .queue(argv.clone())
            .unwrap_err()
            .code,
        "resource_limit"
    );
    let mut count = 0;
    while count < REQUEST_LIMIT {
        loop_.dispatch(Duration::from_secs(2), &mut count).unwrap();
    }
    launcher.as_source_mut().queue(argv).unwrap();
    while count < REQUEST_LIMIT + 1 {
        loop_.dispatch(Duration::from_secs(2), &mut count).unwrap();
    }
}

#[test]
fn startup_waits_for_the_session_and_xwayland_drains_past_capacity_and_runs_once() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = Launcher::new(
        directory.path().join("wayland"),
        directory.path().join("control"),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let observations =
        crate::control::Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let handle = loop_.handle();
    let watcher = handle.clone();
    let launcher = Dispatcher::new(launcher, move |event: Completion, _, count: &mut usize| {
        *count += 1;
        complete(&watcher, event, &observations)
    });
    handle.register_dispatcher(launcher.clone()).unwrap();
    let mut programs = vec![vec!["/afar/nonexistent-startup".into()].into()];
    let count = REQUEST_LIMIT + 2;
    for index in 0..count {
        programs.push(
            vec![
                "/usr/bin/python3".into(),
                "-c".into(),
                "import os,sys;open(sys.argv[1],'a').write(os.environ['DISPLAY']+'\\n')".into(),
                directory
                    .path()
                    .join(index.to_string())
                    .to_str()
                    .unwrap()
                    .into(),
            ]
            .into(),
        );
    }
    launcher.as_source_mut().startup(programs, true);
    let mut completed = 0;
    loop_
        .dispatch(Duration::from_millis(20), &mut completed)
        .unwrap();
    assert_eq!(completed, 0, "startup ran before session readiness");
    launcher
        .as_source_mut()
        .set_xwayland(Some((":88".into(), directory.path().join("authority"))))
        .unwrap();
    loop_
        .dispatch(Duration::from_millis(20), &mut completed)
        .unwrap();
    assert_eq!(
        completed, 0,
        "XWayland readiness bypassed session readiness"
    );
    launcher.as_source_mut().ready().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while completed < count + 1
        || (0..count).any(|index| {
            fs::read_to_string(directory.path().join(index.to_string()))
                .ok()
                .as_deref()
                != Some(":88\n")
        })
    {
        assert!(
            std::time::Instant::now() < deadline,
            "startup queue stopped draining"
        );
        loop_
            .dispatch(Duration::from_millis(20), &mut completed)
            .unwrap();
    }
    // Output reactivation and later XWayland events must not relaunch startup jobs.
    launcher.as_source_mut().ready().unwrap();
    launcher.as_source_mut().set_xwayland(None).unwrap();
    loop_
        .dispatch(Duration::from_millis(20), &mut completed)
        .unwrap();
    assert_eq!(completed, count + 1);
    for index in 0..count {
        assert_eq!(
            fs::read_to_string(directory.path().join(index.to_string())).unwrap(),
            ":88\n"
        );
    }
}

#[test]
fn isolated_agent_launch_sets_agent_wayland_display_and_scrubs_host_control_and_x11() {
    let directory = tempfile::tempdir().unwrap();
    let host_wayland = directory.path().join("host-wayland.sock");
    let host_control = directory.path().join("host-control.sock");
    let agent_wayland = directory.path().join("agent-wayland.sock");
    let report = directory.path().join("isolated-env.json");

    let mut launcher = Launcher::new(host_wayland, host_control).unwrap();
    launcher
        .set_xwayland(Some((":99".into(), directory.path().join("xauth"))))
        .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let observations =
        crate::control::Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let handle = loop_.handle();
    let watcher = handle.clone();
    let dispatcher = Dispatcher::new(launcher, move |event: Completion, _, count: &mut usize| {
        *count += 1;
        complete(&watcher, event, &observations)
    });
    handle.register_dispatcher(dispatcher.clone()).unwrap();

    let argv: Arc<[String]> = vec![
        "/usr/bin/python3".into(),
        "-c".into(),
        "import os,sys,json;open(sys.argv[1],'w').write(json.dumps({'wayland':os.getenv('WAYLAND_DISPLAY'),'control':os.getenv('AFAR_CONTROL_SOCKET'),'display':os.getenv('DISPLAY'),'authority':os.getenv('XAUTHORITY')}))".into(),
        report.to_str().unwrap().into(),
    ]
    .into();
    dispatcher
        .as_source_mut()
        .request_isolated(agent_wayland.clone(), argv, None)
        .unwrap();

    let mut completed = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while completed < 1 || !report.exists() {
        assert!(std::time::Instant::now() < deadline);
        loop_
            .dispatch(Duration::from_millis(20), &mut completed)
            .unwrap();
    }
    let env: afar_control::Value =
        afar_control::serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(env["wayland"], agent_wayland.to_str().unwrap());
    assert!(env["control"].is_null());
    assert!(env["display"].is_null());
    assert!(env["authority"].is_null());
}

fn assert_detached_session_report(report: &std::path::Path, parent_sid: i32) {
    let record: afar_control::Value =
        afar_control::serde_json::from_str(&fs::read_to_string(report).unwrap()).unwrap();
    let pid = record["pid"].as_i64().unwrap();
    let pgid = record["pgid"].as_i64().unwrap();
    let sid = record["sid"].as_i64().unwrap();
    assert_eq!(pid, pgid);
    assert_eq!(pid, sid);
    assert_ne!(sid, i64::from(parent_sid));
    assert_eq!(record["tty_nr"], 0);
    assert_eq!(record["dev_tty_errno"], i64::from(nix::libc::ENXIO));
    assert_eq!(
        record["fds"],
        afar_control::json!(["/dev/null", "/dev/null", "/dev/null"])
    );
}

#[test]
fn spawn_detaches_child_into_new_session_and_redirects_stdio_to_dev_null() {
    let directory = tempfile::tempdir().unwrap();
    let wayland = directory.path().join("wayland.sock");
    let control = directory.path().join("control.sock");
    let launcher_report = directory.path().join("launcher-detached.json");
    let direct_report = directory.path().join("direct-detached.json");

    let script = r#"import os,sys,json
with open('/proc/self/stat') as f:
    tty_nr = int(f.read().rsplit(')', 1)[1].split()[4])
try:
    fd = os.open('/dev/tty', os.O_RDWR)
    os.close(fd)
    dev_tty_errno = None
except OSError as e:
    dev_tty_errno = e.errno
with open(sys.argv[1], 'w') as f:
    json.dump({
        'pid': os.getpid(),
        'pgid': os.getpgrp(),
        'sid': os.getsid(0),
        'tty_nr': tty_nr,
        'dev_tty_errno': dev_tty_errno,
        'fds': [os.readlink(f'/proc/self/fd/{fd}') for fd in (0, 1, 2)],
    }, f)
"#;

    let launcher = Launcher::new(wayland, control).unwrap();
    let mut server = WaylandServer::new().unwrap();
    let observations =
        crate::control::Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut loop_ = EventLoop::<Results>::try_new().unwrap();
    let handle = loop_.handle();
    let watcher = handle.clone();
    let dispatcher = Dispatcher::new(launcher, move |event: Completion, _, state: &mut Results| {
        state.count += 1;
        if let Ok(process) = &event.result {
            state.pid = Some(process.pid);
            state.exit = Some(process.exit.try_clone()?);
        }
        complete(&watcher, event, &observations)
    });
    handle.register_dispatcher(dispatcher.clone()).unwrap();

    let argv: Arc<[String]> = vec![
        "/usr/bin/python3".into(),
        "-c".into(),
        script.into(),
        launcher_report.to_str().unwrap().into(),
    ]
    .into();
    dispatcher
        .as_source_mut()
        .request(argv, None)
        .unwrap();

    let mut state = Results {
        count: 0,
        failures: Vec::new(),
        exit: None,
        pid: None,
    };
    while state.count < 1 {
        loop_.dispatch(Duration::from_secs(2), &mut state).unwrap();
    }
    let mut descriptors = [PollFd::new(state.exit.as_ref().unwrap(), PollFlags::IN)];
    assert_eq!(
        poll(
            &mut descriptors,
            Some(&Timespec {
                tv_sec: 2,
                tv_nsec: 0
            })
        )
        .unwrap(),
        1
    );
    loop_.dispatch(Duration::ZERO, &mut state).unwrap();

    let parent_sid = nix::unistd::getsid(None).unwrap().as_raw();
    assert_detached_session_report(&launcher_report, parent_sid);

    let pid = spawn_detached_current_env(
        OsStr::new("/usr/bin/python3"),
        &[
            OsStr::new("-c"),
            OsStr::new(script),
            direct_report.as_os_str(),
        ],
    )
    .unwrap();
    waitpid(Some(pid), WaitOptions::empty()).unwrap();
    assert_detached_session_report(&direct_report, parent_sid);
}

#[test]
fn gpu_launch_policy_routes_prime_offload_and_clears_inherited_vars_in_integrated_mode() {
    let nv_env = vec![
        ("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()),
        ("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into()),
        ("__VK_LAYER_NV_optimus".into(), "NVIDIA_only".into()),
    ];
    let hybrid = GpuLaunchPolicy {
        mode: afar_core::backend::GpuMode::Hybrid,
        offload: vec!["blender".into(), "game-*".into()],
        discrete_env: nv_env.clone(),
    };

    // Matching executable basename gets NVIDIA PRIME offload in hybrid mode.
    let mut vars = BTreeMap::new();
    apply_gpu_environment(&mut vars, &hybrid, LaunchGpu::Auto, "/usr/bin/blender");
    assert_eq!(vars.get(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")), Some(&OsString::from("1")));
    assert_eq!(vars.get(OsStr::new("__GLX_VENDOR_LIBRARY_NAME")), Some(&OsString::from("nvidia")));

    // Matching glob gets offload; non-matching app stays untouched.
    let mut glob_vars = BTreeMap::new();
    apply_gpu_environment(&mut glob_vars, &hybrid, LaunchGpu::Auto, "game-launcher");
    assert_eq!(glob_vars.get(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")), Some(&OsString::from("1")));

    let mut plain_vars = BTreeMap::new();
    apply_gpu_environment(&mut plain_vars, &hybrid, LaunchGpu::Auto, "/usr/bin/kitty");
    assert!(!plain_vars.contains_key(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")));

    // Explicit per-spawn Discrete override works even for non-matching apps.
    let mut forced_dgpu = BTreeMap::new();
    apply_gpu_environment(&mut forced_dgpu, &hybrid, LaunchGpu::Discrete, "kitty");
    assert_eq!(forced_dgpu.get(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")), Some(&OsString::from("1")));

    // Explicit Integrated override strips inherited PRIME env variables.
    let mut forced_igpu = BTreeMap::new();
    forced_igpu.insert("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into());
    forced_igpu.insert("DRI_PRIME".into(), "1".into());
    apply_gpu_environment(&mut forced_igpu, &hybrid, LaunchGpu::Integrated, "blender");
    assert!(!forced_igpu.contains_key(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")));
    assert!(!forced_igpu.contains_key(OsStr::new("DRI_PRIME")));

    // Integrated session mode strips inherited PRIME env vars by default.
    let integrated = GpuLaunchPolicy {
        mode: afar_core::backend::GpuMode::Integrated,
        offload: vec!["blender".into()],
        discrete_env: nv_env,
    };
    let mut igpu_vars = BTreeMap::new();
    igpu_vars.insert("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into());
    apply_gpu_environment(&mut igpu_vars, &integrated, LaunchGpu::Auto, "blender");
    assert!(!igpu_vars.contains_key(OsStr::new("__NV_PRIME_RENDER_OFFLOAD")));
}
