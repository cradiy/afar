use super::switching::tap;
use super::*;
use afar_core::wayland::ScreenshotTarget;

const KEY_ESC: u32 = 1;
const KEY_ENTER: u32 = 28;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTALT: u32 = 56;
const KEY_SYSRQ: u32 = 99;
const KEY_O: u32 = 24;
const KEY_LEFTMETA: u32 = 125;

#[test]
fn print_and_ctrl_print_drive_region_and_active_output_screenshots() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let first = server.output_identity().unwrap();
    let second = output_layout::second(&mut server);

    let mut client = Client::new(&mut server);
    let win = client.window(&mut server, (320, 200));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&win.id, (40, 40).into());
    commands::execute(&mut server, Command::Focus(win.id.clone()));
    policy.reconcile_windows(&mut server, true);

    // Entering region screenshot mode closes an active overview cleanly.
    chord(&mut server, &mut policy, &[KEY_LEFTMETA, KEY_O]);
    assert!(policy.overview.is_active());

    tap(&mut server, &mut policy, KEY_SYSRQ);
    assert!(!policy.overview.is_active());
    assert!(server.screenshot_active());
    assert!(server.take_screenshot_request().is_none());

    // Escape cancels interactive selection without queueing a capture.
    tap(&mut server, &mut policy, KEY_ESC);
    assert!(!server.screenshot_active());
    assert!(server.take_screenshot_request().is_none());

    // Print followed by Enter confirms a fullscreen capture of the active output.
    tap(&mut server, &mut policy, KEY_SYSRQ);
    assert!(server.screenshot_active());
    tap(&mut server, &mut policy, KEY_ENTER);
    assert!(!server.screenshot_active());
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Output(first.clone()))
    );

    // Ctrl+Print targets the output under the pointer (second output at (1200, 100)).
    server.pointer_motion((1300.0, 200.0).into(), InputTime::now());
    chord(&mut server, &mut policy, &[KEY_LEFTCTRL, KEY_SYSRQ]);
    assert!(!server.screenshot_active());
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Output(second))
    );
}

#[test]
fn control_commands_drive_region_and_fullscreen_screenshots() {
    use afar_control::{Action, Invocation};
    use afar_core::wayland::OperationOutcome;

    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();

    for action in [Action::Screenshot {}, Action::ScreenshotScreen {}] {
        let error = policy
            .execute_control(
                &mut server,
                Invocation {
                    action,
                    target: None,
                },
            )
            .unwrap_err();
        assert_eq!(error.code, "no_output");
    }

    output(&mut server, (1000, 600), 1.);
    let out = server.output_identity().unwrap();

    assert!(matches!(
        policy.execute_control(
            &mut server,
            Invocation {
                action: Action::Screenshot {},
                target: None,
            },
        ),
        Ok(crate::policy::ControlEffect::Window(
            OperationOutcome::Applied
        ))
    ));
    assert!(server.screenshot_active());

    assert!(matches!(
        policy.execute_control(
            &mut server,
            Invocation {
                action: Action::Screenshot {},
                target: None,
            },
        ),
        Ok(crate::policy::ControlEffect::Window(
            OperationOutcome::Unchanged
        ))
    ));

    assert!(matches!(
        policy.execute_control(
            &mut server,
            Invocation {
                action: Action::ScreenshotScreen {},
                target: None,
            },
        ),
        Ok(crate::policy::ControlEffect::Window(
            OperationOutcome::Applied
        ))
    ));
    assert!(!server.screenshot_active());
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Output(out))
    );
}

#[test]
fn window_screenshot_shortcut_control_and_rpc_capture_target_windows() {
    use afar_control::{Action, Invocation, Request, json};
    use afar_core::wayland::OperationOutcome;

    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);

    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (220, 140));
    let second = client.window(&mut server, (160, 100));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&first.id, (20, 20).into());
    server.place_window(&second.id, (40, 40).into());
    commands::execute(&mut server, Command::Focus(second.id.clone()));
    policy.reconcile_windows(&mut server, true);

    // Alt+Print captures the focused window.
    chord(&mut server, &mut policy, &[KEY_LEFTALT, KEY_SYSRQ]);
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Window(second.id.clone()))
    );

    // command.execute screenshot.window honors an explicit target handle.
    let first_handle = format!(
        "w{}",
        server.window(&first.id).unwrap().mapping_order().unwrap()
    );
    assert!(matches!(
        policy.execute_control(
            &mut server,
            Invocation {
                action: Action::ScreenshotWindow {},
                target: Some(first_handle.clone()),
            },
        ),
        Ok(crate::policy::ControlEffect::Window(
            OperationOutcome::Applied
        ))
    ));
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Window(first.id.clone()))
    );

    // window.screenshot RPC validates parameters, captures offscreen PNG to explicit path,
    // and formats the structured reply.
    let temp = tempfile::tempdir().unwrap();
    let png_path = temp.path().join("nested/first.png");
    let bad = crate::control::window_screenshot_params(
        &server,
        &Request {
            id: "bad".into(),
            method: "window.screenshot".into(),
            params: json!({"target": first_handle, "path": "relative.png"})
                .as_object()
                .unwrap()
                .clone(),
        },
    )
    .err()
    .unwrap();
    assert_eq!(bad.code, "invalid_params");

    let req = crate::control::window_screenshot_params(
        &server,
        &Request {
            id: "ok".into(),
            method: "window.screenshot".into(),
            params: json!({"target": first_handle, "path": png_path.to_str().unwrap()})
                .as_object()
                .unwrap()
                .clone(),
        },
    )
    .unwrap();
    let captured = server
        .capture_screenshot_png(&ScreenshotTarget::Window(req.window))
        .unwrap();
    let saved = crate::screenshot::save_captured_to_path(captured, req.path.as_deref()).unwrap();
    let reply = crate::control::window_screenshot_reply(&req.handle, Ok(saved)).unwrap();
    assert_eq!(reply["window"], first_handle);
    assert_eq!(reply["path"], png_path.to_str().unwrap());
    assert_eq!(reply["width"], 220);
    assert_eq!(reply["height"], 140);
    assert!(png_path.is_file());
    let written = std::fs::read(&png_path).unwrap();
    assert!(written.starts_with(b"\x89PNG\r\n\x1a\n"));

    assert!(server.set_window_minimized(&first.id, true));
    let minimized_err = crate::control::window_screenshot_params(
        &server,
        &Request {
            id: "min".into(),
            method: "window.screenshot".into(),
            params: json!({"target": first_handle}).as_object().unwrap().clone(),
        },
    )
    .err()
    .unwrap();
    assert_eq!(minimized_err.code, "blocked_target");
}
