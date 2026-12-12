use super::switching::{Keys, key};
use super::*;

#[test]
fn spawn_bindings_work_without_focus_capture_argv_and_keep_inhibited_text_and_releases_intact() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        Settings::parse(
            std::path::Path::new("spawn.kdl"),
            r#"bindings { bind "Super+Return" { app.spawn "test-terminal"; } }"#,
        )
        .unwrap(),
    )
    .unwrap();
    chord(&mut server, &mut policy, &[125, 28]);
    assert_eq!(policy.take_spawn().unwrap().as_ref(), &["test-terminal"]);
    assert!(policy.take_spawn().is_none());
    let invocation = afar_control::Invocation::parse(
        afar_control::json!({
            "action":"app.spawn", "args":{"argv":["test-terminal","two words","$(touch marker)",""]}
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    let crate::policy::ControlEffect::Spawn(argv, launch_gpu) =
        policy.execute_control(&mut server, invocation).unwrap()
    else {
        panic!("spawn tried to operate on a window")
    };
    assert_eq!(launch_gpu, crate::launch::LaunchGpu::Auto);
    assert_eq!(
        argv.as_ref(),
        &["test-terminal", "two words", "$(touch marker)", ""]
    );
    assert_eq!(
        policy
            .execute_control(
                &mut server,
                afar_control::Invocation {
                    action: afar_control::Action::Spawn {
                        gpu: None,
                        argv: vec!["test-terminal".into()]
                    },
                    target: Some("focused".into())
                }
            )
            .unwrap_err()
            .code,
        "invalid_params"
    );

    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[125, 28]);
    client.sync(&mut server);
    assert!(policy.take_spawn().is_none());
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 28)
            .count(),
        2
    );
    inhibitor.destroy();
    client.sync(&mut server);
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    key(&mut server, &mut policy, 28, KeyState::Pressed);
    assert_eq!(policy.take_spawn().unwrap().as_ref(), &["test-terminal"]);
    assert!(
        policy
            .offer_configuration(
                &mut server,
                Settings::parse(
                    std::path::Path::new("spawn.kdl"),
                    r#"bindings { bind "Super+Return" { app.spawn "new-terminal" "two words"; } }"#
                )
                .unwrap()
            )
            .unwrap()
    );
    key(&mut server, &mut policy, 28, KeyState::Released);
    key(&mut server, &mut policy, 125, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 28)
            .count(),
        2,
        "a consumed launch press leaked its release after reload"
    );
    chord(&mut server, &mut policy, &[125, 28]);
    assert_eq!(
        policy.take_spawn().unwrap().as_ref(),
        &["new-terminal", "two words"]
    );
    assert!(policy.take_spawn().is_none());
}

use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as lock_manager, ext_session_lock_v1 as lock_surface,
};
pub(super) type LockGlobal =
    std::sync::Arc<std::sync::Mutex<Option<lock_manager::ExtSessionLockManagerV1>>>;
delegate_noop!(Probe: lock_manager::ExtSessionLockManagerV1);
delegate_noop!(Probe: ignore lock_surface::ExtSessionLockV1);

impl Dispatch<wl_registry::WlRegistry, LockGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &LockGlobal,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "ext_session_lock_manager_v1"
        {
            *global.lock().unwrap() = Some(registry.bind(name, 1, queue, ()));
        }
    }
}

#[test]
fn spawn_stays_blocked_during_a_real_session_lock_and_resumes_only_after_unlock() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    let mut policy = DesktopPolicy::new(
        &mut server,
        Settings::parse(
            std::path::Path::new("spawn.kdl"),
            r#"bindings { bind "Super+Return" { app.spawn "test-terminal"; } }"#,
        )
        .unwrap(),
    )
    .unwrap();
    let mut client = Client::new(&mut server);
    let global = LockGlobal::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(&mut server);
    let lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&client.queue.handle(), ());
    client.sync(&mut server);
    assert!(server.session_locked());
    let invocation = || afar_control::Invocation {
        action: afar_control::Action::Spawn {
            gpu: None,
            argv: vec!["test-terminal".into()],
        },
        target: None,
    };
    assert_eq!(
        policy
            .execute_control(&mut server, invocation())
            .unwrap_err()
            .code,
        "locked"
    );
    chord(&mut server, &mut policy, &[125, 28]);
    assert!(policy.take_spawn().is_none());
    assert!(server.confirm_headless_session_lock());
    client.sync(&mut server);
    lock.unlock_and_destroy();
    client.sync(&mut server);
    let crate::policy::ControlEffect::Spawn(_, _) =
        policy.execute_control(&mut server, invocation()).unwrap()
    else {
        panic!("unlocked launch resolved a window")
    };
    chord(&mut server, &mut policy, &[125, 28]);
    assert_eq!(policy.take_spawn().unwrap().as_ref(), &["test-terminal"]);
}

#[test]
fn allow_when_locked_spawn_works_under_session_lock_while_session_quit_requires_unlock() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    let mut policy = DesktopPolicy::new(
        &mut server,
        Settings::parse(
            std::path::Path::new("locked-controls.kdl"),
            r#"
            bindings {
                bind "Super+Return" { app.spawn "test-terminal"; }
                bind "Super+Shift+Return" allow-when-locked=#true { app.spawn "media-helper" "up"; }
                bind "Super+Shift+E" { session.quit; }
            }
            "#,
        )
        .unwrap(),
    )
    .unwrap();
    let mut client = Client::new(&mut server);
    let global = LockGlobal::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(&mut server);
    let lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&client.queue.handle(), ());
    client.sync(&mut server);
    assert!(server.session_locked());

    // Opted-in spawn binding runs while locked; regular spawn, quit, and IPC quit do not.
    chord(&mut server, &mut policy, &[125, 42, 28]);
    assert_eq!(
        policy.take_spawn().unwrap().as_ref(),
        &["media-helper", "up"]
    );
    chord(&mut server, &mut policy, &[125, 28]);
    assert!(policy.take_spawn().is_none());
    chord(&mut server, &mut policy, &[125, 42, 18]);
    assert!(!policy.take_quit_requested());

    let quit_ipc = || afar_control::Invocation {
        action: afar_control::Action::SessionQuit {},
        target: None,
    };
    assert_eq!(
        policy
            .execute_control(&mut server, quit_ipc())
            .unwrap_err()
            .code,
        "locked"
    );
    assert!(server.confirm_headless_session_lock());
    client.sync(&mut server);

    // Unlock and verify both KDL and IPC session.quit take effect and targeted IPC is rejected.
    lock.unlock_and_destroy();
    client.sync(&mut server);
    assert!(!server.session_locked());

    chord(&mut server, &mut policy, &[125, 42, 18]);
    assert!(policy.take_quit_requested());
    assert!(!policy.take_quit_requested());

    assert!(matches!(
        policy.execute_control(&mut server, quit_ipc()).unwrap(),
        crate::policy::ControlEffect::Quit
    ));
    assert_eq!(
        policy
            .execute_control(
                &mut server,
                afar_control::Invocation {
                    action: afar_control::Action::SessionQuit {},
                    target: Some("focused".into()),
                }
            )
            .unwrap_err()
            .code,
        "invalid_params"
    );
}
