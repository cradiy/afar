use super::{
    native_client::{Process, wait_color},
    *,
};
use elara_core::wayland::{XWaylandEvent, XWaylandOptions};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputTime},
    input::pointer::AxisFrame,
};
use std::{
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

// Frame updates require keyboard and pointer input through the X11 client.
const PROGRAM: &str = r#"
import os, sys, tty
sys.stderr = open(sys.argv[2], 'a', buffering=1)
tty.setraw(0)
def paint(color):
    os.write(1, ('\x1b[?25l\x1b]11;' + color + '\x07\x1b[2J\x1b[H').encode())
paint('#ff0000')
with open(sys.argv[1], 'wb') as ready: ready.write(b'ready')
for key, color in [(b'J', '#00ff00'), (b'k', '#0000ff')]:
    actual = os.read(0, 1)
    if actual != key:
        print('unexpected key', repr(actual), file=sys.stderr, flush=True)
        sys.exit(70)
    paint(color)
os.write(1, b'\x1b[?1000h\x1b[?1006h')
os.write(1, b'\x1b[?1000$p')
mode = b''
while not mode.endswith(b'y'):
    mode += os.read(0, 1)
assert mode == b'\x1b[?1000;1$y', repr(mode)
with open(sys.argv[1] + '.pointer', 'wb') as ready: ready.write(b'ready')
for button, ending in [(0, b'M'), (0, b'm'), (65, b'M')]:
    packet = b''
    while not packet.endswith((b'M', b'm')):
        packet += os.read(0, 1)
    assert packet.startswith(b'\x1b[<') and packet[-1:] == ending, repr(packet)
    code, x, y = map(int, packet[3:-1].split(b';'))
    assert code == button and x > 0 and y > 0, repr(packet)
os.write(1, b'\x1b[?1000l\x1b[?1006l')
paint('#00ffff')
while os.read(0, 1): pass
"#;

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    xwayland: &OsStr,
    native: &mut Client,
) {
    enum Exit {
        Close,
        ClientCrash,
        ServerStop,
    }
    for exit in [Exit::Close, Exit::ClientCrash, Exit::ServerStop] {
        let directory = tempfile::tempdir().unwrap();
        let log_path = directory.path().join("x11-client.log");
        let x_log_path = directory.path().join("xwayland.log");
        let ready_path = directory.path().join("ready");
        dispatcher
            .as_source_mut()
            .server_mut()
            .start_xwayland(XWaylandOptions {
                executable: xwayland.into(),
                runtime_directory: directory.path().into(),
                startup_timeout: Duration::from_secs(5),
                stderr: Stdio::from(File::create(&x_log_path).unwrap()),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let (display, authority) = loop {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            if let Some(event) = dispatcher
                .as_source_mut()
                .server_mut()
                .take_xwayland_event()
            {
                match event {
                    XWaylandEvent::Ready {
                        display,
                        xauthority,
                    } => break (display, xauthority),
                    event => panic!(
                        "XWayland failed: {event:?}; {}",
                        fs::read_to_string(&x_log_path).unwrap()
                    ),
                }
            }
            assert!(Instant::now() < deadline);
        };
        let kitty = std::env::var_os("ELARA_KITTY_EXECUTABLE")
            .expect("X11 GPU acceptance requires the installed Kitty executable");
        let output = File::create(&log_path).unwrap();
        let geometry = runtime.output.geometry();
        let logical = geometry
            .size
            .to_f64()
            .to_logical(geometry.scale)
            .to_i32_round::<i32>();
        let mut command = Command::new(kitty);
        command.args([
            "--config",
            "NONE",
            "--class",
            "elara-x11-acceptance",
            "--title",
            "Elara isolated X11 client",
        ]);
        for option in [
            "linux_display_server=x11",
            "hide_window_decorations=yes",
            "confirm_os_window_close=0",
            "remember_window_size=no",
            "background=#ff0000",
            "background_opacity=1",
            "window_padding_width=0",
            "window_margin_width=0",
            "sync_to_monitor=no",
            "repaint_delay=0",
            "input_delay=0",
            "enable_audio_bell=no",
        ] {
            command.args(["--override", option]);
        }
        for option in [
            format!("initial_window_width={}", logical.w),
            format!("initial_window_height={}", logical.h),
        ] {
            command.args(["--override", &option]);
        }
        command
            .args(["/usr/bin/python3", "-c", PROGRAM])
            .arg(&ready_path)
            .arg(&log_path)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("KITTY_LISTEN_ON")
            .env_remove("KITTY_WINDOW_ID")
            .env("DISPLAY", &display)
            .env("XAUTHORITY", &authority)
            .env("XDG_RUNTIME_DIR", directory.path())
            .env("XDG_CONFIG_HOME", directory.path().join("config"))
            .env("XDG_CACHE_HOME", directory.path().join("cache"))
            .env("XDG_DATA_HOME", directory.path().join("data"))
            .env("XDG_STATE_HOME", directory.path().join("state"))
            .env("MESA_SHADER_CACHE_DIR", directory.path().join("shaders"))
            .current_dir(directory.path())
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output));
        let mut process = Process(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        let id = loop {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            if let Some(id) = dispatcher
                .as_source_ref()
                .server()
                .windows()
                .find(|window| window.x11_window_id().is_some() && window.is_mapped())
                .map(|window| window.id().clone())
            {
                break id;
            }
            assert!(
                process.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "X11 Kitty did not map: {}; {}",
                fs::read_to_string(&log_path).unwrap(),
                fs::read_to_string(&x_log_path).unwrap()
            );
        };
        let previous_focus = dispatcher
            .as_source_ref()
            .server()
            .keyboard_focus()
            .cloned();
        assert!(
            dispatcher
                .as_source_mut()
                .server_mut()
                .place_window(&id, (17, 19).into())
        );
        // Shift is held across the native-to-X11 handoff, including any
        // asynchronous timestamp/focus response before key delivery is opened.
        {
            let mut source = dispatcher.as_source_mut();
            let server = source.server_mut();
            server.keyboard_key(
                smithay::input::keyboard::Keycode::new(50),
                smithay::backend::input::KeyState::Pressed,
                smithay::backend::input::InputTime::now(),
            );
            assert!(server.set_keyboard_focus(Some(&id)));
        }
        // The configured background can map before the terminal's PTY child
        // starts. Admit update commands only after that child is reading them.
        while !ready_path.exists() {
            assert!(
                process.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "X11 terminal PTY did not become ready: {}",
                fs::read_to_string(&log_path).unwrap()
            );
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            drop(native_client::frame(loop_, runtime, dispatcher, &id));
        }
        let red = wait_color(
            loop_,
            runtime,
            dispatcher,
            &mut process,
            &id,
            0xff0000ff,
            &log_path,
        );
        for (code, color) in [(44, 0xff00ff00), (45, 0xffff0000)] {
            if code == 44 && std::env::var_os("ELARA_TEST_KEYBOARD_INPUT").is_some() {
                println!("ready: X11 keyboard input (J)");
            } else {
                let mut source = dispatcher.as_source_mut();
                let server = source.server_mut();
                for state in [
                    smithay::backend::input::KeyState::Pressed,
                    smithay::backend::input::KeyState::Released,
                ] {
                    server.keyboard_key(
                        smithay::input::keyboard::Keycode::new(code),
                        state,
                        smithay::backend::input::InputTime::now(),
                    );
                }
                server.flush().unwrap();
            }
            drop(wait_color(
                loop_,
                runtime,
                dispatcher,
                &mut process,
                &id,
                color,
                &log_path,
            ));
            if code == 44 {
                let mut source = dispatcher.as_source_mut();
                source.server_mut().keyboard_key(
                    smithay::input::keyboard::Keycode::new(50),
                    smithay::backend::input::KeyState::Released,
                    smithay::backend::input::InputTime::now(),
                );
                source.server_mut().flush().unwrap();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready_path.with_extension("pointer").exists() {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            assert!(
                Instant::now() < deadline,
                "X11 terminal did not enable mouse reporting"
            );
        }
        dispatcher
            .as_source_mut()
            .server_mut()
            .place_window(&id, (0, 0).into());
        let pointer_target = dispatcher
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .surface_id()
            .clone();
        dispatcher
            .as_source_mut()
            .server_mut()
            .pointer_motion((-1., -1.).into(), InputTime::now());
        if std::env::var_os("ELARA_TEST_POINTER_INPUT").is_some() {
            println!("ready: X11 pointer motion");
        } else {
            dispatcher.as_source_mut().server_mut().pointer_motion(
                (f64::from(logical.w) / 2., f64::from(logical.h) / 2.).into(),
                InputTime::now(),
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            let source = dispatcher.as_source_ref();
            let server = source.server();
            if server.pointer_focus() == Some(pointer_target.clone())
                && matches!(
                    server.cursor_image(),
                    elara_core::wayland::CursorImage::Surface { .. }
                )
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "X11 client did not establish pointer focus and cursor"
            );
        }
        if std::env::var_os("ELARA_TEST_POINTER_INPUT").is_some() {
            println!("ready: X11 pointer buttons and wheel");
        } else {
            {
                let mut source = dispatcher.as_source_mut();
                let server = source.server_mut();
                for state in [ButtonState::Pressed, ButtonState::Released] {
                    server.pointer_button(0x110, state, InputTime::now());
                }
            }
            // Kitty establishes its XI2 valuator baseline on the first frame.
            // The raw X11 regression separately checks exact notch delivery.
            for _ in 0..2 {
                {
                    let mut source = dispatcher.as_source_mut();
                    let server = source.server_mut();
                    server.pointer_axis(
                        AxisFrame::new(InputTime::now())
                            .source(AxisSource::Wheel)
                            .value(Axis::Vertical, 15.)
                            .v120(Axis::Vertical, 120),
                    );
                    server.flush().unwrap();
                }
                loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
            }
        }
        drop(wait_color(
            loop_,
            runtime,
            dispatcher,
            &mut process,
            &id,
            0xffffff00,
            &log_path,
        ));
        println!("passed: X11 Kitty received mouse press/release and wheel and repainted");
        let previous_size = dispatcher
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .geometry()
            .unwrap()
            .size;
        dispatcher
            .as_source_mut()
            .server_mut()
            .configure_window(&id, (320, 160).into());
        let deadline = Instant::now() + Duration::from_secs(5);
        while dispatcher
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .geometry()
            .unwrap()
            .size
            == previous_size
        {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            drop(native_client::frame(loop_, runtime, dispatcher, &id));
            assert!(Instant::now() < deadline, "X11 resize never committed");
        }
        drop(wait_color(
            loop_,
            runtime,
            dispatcher,
            &mut process,
            &id,
            0xffffff00,
            &log_path,
        ));
        dispatcher.as_source_mut().server_mut().keyboard_key(
            smithay::input::keyboard::Keycode::new(50),
            smithay::backend::input::KeyState::Pressed,
            smithay::backend::input::InputTime::now(),
        );
        dispatcher
            .as_source_mut()
            .server_mut()
            .pointer_motion((48., 48.).into(), InputTime::now());
        dispatcher.as_source_mut().server_mut().pointer_button(
            0x110,
            ButtonState::Pressed,
            InputTime::now(),
        );
        let pointer_target = dispatcher
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .surface_id()
            .clone();
        match exit {
            Exit::Close => assert!(dispatcher.as_source_mut().server_mut().close_window(&id)),
            Exit::ClientCrash => process.0.kill().unwrap(),
            Exit::ServerStop => {
                dispatcher
                    .as_source_mut()
                    .server_mut()
                    .stop_xwayland()
                    .unwrap();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while dispatcher.as_source_ref().server().window(&id).is_some()
            || process.0.try_wait().unwrap().is_none()
        {
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            assert!(
                Instant::now() < deadline,
                "X11 exit retained live window or client: {}",
                fs::read_to_string(&log_path).unwrap()
            );
        }
        assert!(
            dispatcher
                .as_source_ref()
                .server()
                .keyboard_focus()
                .is_none()
        );
        assert_ne!(
            dispatcher.as_source_ref().server().pointer_focus(),
            Some(pointer_target)
        );
        if let Some(previous) = &previous_focus {
            assert!(
                dispatcher
                    .as_source_mut()
                    .server_mut()
                    .set_keyboard_focus(Some(previous))
            );
        }
        native.sync_with(|| loop_.dispatch(Duration::from_millis(10), runtime).unwrap());
        assert!(
            native.probe.keyboard.enter_keys.is_empty(),
            "X11 exit leaked a held key into the restored native window"
        );
        if !matches!(exit, Exit::ServerStop) {
            dispatcher
                .as_source_mut()
                .server_mut()
                .stop_xwayland()
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(event) = dispatcher
                .as_source_mut()
                .server_mut()
                .take_xwayland_event()
            {
                assert!(matches!(event, XWaylandEvent::Exited { .. }));
                break;
            }
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            assert!(Instant::now() < deadline);
        }
        assert!(!authority.exists());
        assert_eq!(
            gpu_pixels(
                runtime.output.renderer(),
                &red,
                Color32F::new(0., 0., 0., 1.)
            ),
            [0xff0000ff; 4],
            "retained X11 buffers changed across updates or server teardown"
        );
        drop(red);
        dispatcher
            .as_source_mut()
            .server_mut()
            .clear_render_cache(runtime.output.renderer())
            .unwrap();
    }
    println!(
        "passed: real X11 Kitty GPU pixels, repeated redraw, constrained resize, WM_DELETE_WINDOW, client crash, live XWayland teardown, retained snapshots, keyboard handoff and native focus restoration"
    );
}
