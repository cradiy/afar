use std::{
    ffi::OsStr,
    fs,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
};

use smithay::{
    backend::input::{InputTime, KeyState},
    input::keyboard::Keycode,
};

use super::*;

// Runs inside the real terminal's PTY. Each color change requires an exact key
// from the compositor; terminal output and EGL buffer production stay in the
// independent client process.
const PROGRAM: &str = r#"
import os, sys, tty
tty.setraw(0)
def paint(color):
    os.write(1, ('\x1b[?25l\x1b]11;' + color + '\x07\x1b[2J\x1b[H').encode())
paint('#ff0000')
with open(sys.argv[1], 'wb') as ready:
    ready.write(b'ready')
for key, color in [(b'j', '#00ff00'), (b'k', '#0000ff'), (b'l', '#ff0000')] * 3 + [(b'j', '#00ff00')]:
    actual = os.read(0, 1)
    if actual != key:
        os.write(2, b'Unexpected terminal input\n')
        sys.exit(70)
    paint(color)
while os.read(0, 1):
    pass
"#;

pub(super) struct Process(pub(super) Child);
impl Drop for Process {
    fn drop(&mut self) {
        // Only this fixture's process is signalled. Closing its PTY also ends
        // the child; Kitty never connects to another terminal instance.
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

fn log(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

pub(super) fn frame(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    id: &elara_core::wayland::WindowId,
) -> Vec<SceneElement<GlesRenderer>> {
    let scene: Vec<_> = dispatcher
        .as_source_ref()
        .server()
        .window_render_elements(id, runtime.output.renderer(), (0., 0.).into(), 1.0.into())
        .unwrap()
        .into_iter()
        .map(SceneElement::from)
        .collect();
    let rendered = render_scene(runtime, &scene, Color32F::new(0., 0., 0., 1.));
    let callbacks = dispatcher.as_source_ref().server().capture_frame_callbacks(
        dispatcher
            .as_source_ref()
            .server()
            .window(id)
            .unwrap()
            .surface_id(),
        &rendered.states,
    );
    let scene = retire_scene(loop_, runtime, rendered.sync, scene);
    let mut source = dispatcher.as_source_mut();
    source
        .server_mut()
        .send_frame_callbacks(callbacks, Duration::from_micros(InputTime::now().micros()));
    source.server_mut().flush().unwrap();
    scene
}

#[track_caller]
pub(super) fn wait_color(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    process: &mut Process,
    id: &elara_core::wayland::WindowId,
    expected: u32,
    log_path: &Path,
) -> Vec<SceneElement<GlesRenderer>> {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    let mut observed = None;
    loop {
        let status = process.0.try_wait().unwrap();
        assert!(
            status.is_none() && Instant::now() < deadline,
            "GPU client did not produce {expected:#x}; status {status:?}, elapsed {:?}, host focused {}, keyboard {:?}, XWayland {:?}, pointer {:?} at {:?}, window {:?}, last pixels {observed:?}: {}",
            started.elapsed(),
            runtime.host_focused,
            dispatcher.as_source_ref().server().keyboard_focus(),
            dispatcher.as_source_ref().server().xwayland_status(),
            dispatcher.as_source_ref().server().pointer_focus(),
            dispatcher.as_source_ref().server().cursor_position(),
            dispatcher
                .as_source_ref()
                .server()
                .window(id)
                .map(|window| (window.surface_id(), window.location(), window.geometry())),
            log(log_path)
        );
        loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
        assert!(
            dispatcher.as_source_ref().server().window(id).is_some(),
            "GPU client window disappeared: {}",
            log(log_path)
        );
        let scene = frame(loop_, runtime, dispatcher, id);
        let pixels = gpu_pixels(
            runtime.output.renderer(),
            &scene,
            Color32F::new(0., 0., 0., 1.),
        );
        observed = Some(pixels);
        if pixels == [expected; 4] {
            return scene;
        }
    }
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &elara_core::wayland::WindowId,
    executable: &OsStr,
) {
    for crash in [false, true] {
        let directory = tempfile::Builder::new()
            .prefix("elara-native-client-")
            .tempdir()
            .unwrap();
        let log_path = directory.path().join("client.log");
        let output = File::create(&log_path).unwrap();
        let ready_path = directory.path().join("ready");
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let baseline = dispatcher.as_source_ref().server().surfaces().len();
        let client = dispatcher
            .as_source_mut()
            .server_mut()
            .insert_client(server_socket)
            .unwrap();
        rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::empty()).unwrap();
        let mut command = Command::new(executable);
        command.args([
            "--config",
            "NONE",
            "--class",
            "elara-native-acceptance",
            "--title",
            "Elara isolated client",
        ]);
        for option in [
            "linux_display_server=wayland",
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
            .arg(&ready_path)
            .env("WAYLAND_SOCKET", socket.as_raw_fd().to_string())
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("KITTY_LISTEN_ON")
            .env_remove("KITTY_WINDOW_ID")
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
        drop(socket);
        let deadline = Instant::now() + Duration::from_secs(10);
        let id = loop {
            assert!(
                process.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "native GPU client failed to map: {}",
                log(&log_path)
            );
            loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
            let source = dispatcher.as_source_ref();
            let server = source.server();
            if let Some(window) = server.windows().find(|window| {
                window.is_mapped()
                    && server
                        .surface(window.surface_id())
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == client.id()
            }) {
                break window.id().clone();
            }
        };
        {
            let mut source = dispatcher.as_source_mut();
            let server = source.server_mut();
            assert!(server.place_window(&id, (17, 19).into()));
            assert!(server.set_keyboard_focus(Some(&id)));
            server.flush().unwrap();
        }
        let initial = wait_color(
            loop_,
            runtime,
            dispatcher,
            &mut process,
            &id,
            0xff0000ff,
            &log_path,
        );
        while !ready_path.exists() {
            assert!(
                process.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "terminal PTY did not become ready: {}",
                log(&log_path)
            );
            drop(frame(loop_, runtime, dispatcher, &id));
            loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
        }
        let content = dispatcher
            .as_source_ref()
            .server()
            .surface_content(
                dispatcher
                    .as_source_ref()
                    .server()
                    .window(&id)
                    .unwrap()
                    .surface_id(),
            )
            .unwrap();
        assert!(
            smithay::wayland::dmabuf::get_dmabuf(&content.buffer).is_ok(),
            "real client must supply GPU DMA-BUFs"
        );
        drop(content);
        for index in 0..10 {
            let (key, color) = [(36, 0xff00ff00), (37, 0xffff0000), (38, 0xff0000ff)][index % 3];
            {
                let mut source = dispatcher.as_source_mut();
                let server = source.server_mut();
                server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
                server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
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
            check_gpu_pixels(runtime.output.renderer(), &initial, [0xff0000ff; 4]);
        }
        dispatcher
            .as_source_mut()
            .server_mut()
            .configure_window(&id, (192, 128).into())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while dispatcher
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .geometry()
            .unwrap()
            .size
            != (192, 128).into()
        {
            assert!(
                Instant::now() < deadline,
                "real client did not commit the configured resize: {}",
                log(&log_path)
            );
            drop(frame(loop_, runtime, dispatcher, &id));
            loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
        }
        let final_scene = wait_color(
            loop_,
            runtime,
            dispatcher,
            &mut process,
            &id,
            0xff00ff00,
            &log_path,
        );
        if crash {
            process.0.kill().unwrap();
        } else {
            assert!(dispatcher.as_source_mut().server_mut().close_window(&id));
        }
        dispatcher.as_source_mut().server_mut().flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
            let status = process.0.try_wait().unwrap();
            if let Some(status) = status
                && dispatcher.as_source_ref().server().window(&id).is_none()
            {
                if !crash {
                    assert!(
                        status.success(),
                        "native client close failed: {}",
                        log(&log_path)
                    );
                }
                break;
            }
            assert!(
                Instant::now() < deadline,
                "native client exit did not clean up: {}",
                log(&log_path)
            );
        }
        assert_eq!(
            dispatcher.as_source_ref().server().surfaces().len(),
            baseline
        );
        check_gpu_pixels(runtime.output.renderer(), &initial, [0xff0000ff; 4]);
        check_gpu_pixels(runtime.output.renderer(), &final_scene, [0xff00ff00; 4]);
        drop(initial);
        drop(final_scene);
        runtime.output.renderer().cleanup_texture_cache().unwrap();
        dispatcher
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(restore));
        dispatcher.as_source_mut().server_mut().flush().unwrap();
    }
    println!(
        "passed: independent Kitty EGL DMA-BUF client, paired keyboard input, repeated GPU updates, resize, retained snapshots, graceful close and process-crash cleanup"
    );
}
