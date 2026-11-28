use super::switching::tap;
use super::*;
use afar_core::wayland::ScreenshotTarget;

const KEY_ESC: u32 = 1;
const KEY_ENTER: u32 = 28;
const KEY_LEFTCTRL: u32 = 29;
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
