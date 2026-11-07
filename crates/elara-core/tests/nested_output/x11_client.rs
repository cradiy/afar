use super::{
    native_client::{Process, wait_color},
    *,
};
use elara_core::wayland::{XWaylandEvent, XWaylandOptions};
use std::{
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

// File commands change the independent terminal's rendered background without
// enabling an X11 keyboard or pointer path in the compositor.
const PROGRAM: &str = r#"
import os, sys, time
path = sys.argv[1]
def paint(color):
    os.write(1, ('\x1b[?25l\x1b]11;' + color + '\x07\x1b[2J\x1b[H').encode())
previous = None
while True:
    with open(path) as source: color = source.read()
    if color != previous:
        paint(color)
        print('painted', color, file=sys.stderr, flush=True)
        if previous is None:
            with open(sys.argv[2], 'wb') as ready: ready.write(b'ready')
        previous = color
    time.sleep(.005)
"#;

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    xwayland: &OsStr,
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
        let command_path = directory.path().join("color");
        let ready_path = directory.path().join("ready");
        fs::write(&command_path, "#ff0000").unwrap();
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
            "initial_window_width=160",
            "initial_window_height=96",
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
        command
            .args(["/usr/bin/python3", "-c", PROGRAM])
            .arg(&command_path)
            .arg(&ready_path)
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
        assert!(
            !dispatcher
                .as_source_mut()
                .server_mut()
                .set_keyboard_focus(Some(&id))
        );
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
        for (text, color) in [("#00ff00", 0xff00ff00), ("#0000ff", 0xffff0000)] {
            let temporary = directory.path().join("next-color");
            fs::write(&temporary, text).unwrap();
            fs::rename(temporary, &command_path).unwrap();
            drop(wait_color(
                loop_,
                runtime,
                dispatcher,
                &mut process,
                &id,
                color,
                &log_path,
            ));
        }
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
            0xffff0000,
            &log_path,
        ));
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
        assert_eq!(
            dispatcher.as_source_ref().server().keyboard_focus(),
            previous_focus.as_ref()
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
        "passed: real X11 Kitty GPU pixels, repeated redraw, constrained resize, WM_DELETE_WINDOW, client crash, live XWayland teardown, retained snapshots and native focus isolation"
    );
}
