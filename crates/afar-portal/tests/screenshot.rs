use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use afar_core::{
    backend::{DeviceRenderer, OutputCapture},
    wayland::{CursorImage, OutputConfiguration, OutputDescription, WaylandServer},
};
use futures_lite::future::block_on;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::{
    backend::{
        input::{ButtonState, InputTime, KeyState},
        renderer::{Color32F, sync::SyncPoint},
    },
    input::{keyboard::Keycode, pointer::CursorIcon},
    utils::DeviceFd,
};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue},
};

type Dict = HashMap<String, OwnedValue>;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

enum InputEvent {
    Click { x: f64, y: f64 },
    Drag { x0: f64, y0: f64, x1: f64, y1: f64 },
    Escape,
}

struct InteractiveServer {
    stop: Option<UnixStream>,
    input_tx: std::sync::mpsc::Sender<InputEvent>,
    crosshair_ready: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for InteractiveServer {
    fn drop(&mut self) {
        self.stop.take();
        self.thread.take().unwrap().join().unwrap();
    }
}

impl InteractiveServer {
    fn new(path: &Path, clear: Color32F) -> Self {
        let path = path.to_owned();
        let (stop, control) = UnixStream::pair().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (input_tx, input_rx) = std::sync::mpsc::channel::<InputEvent>();
        let crosshair_ready = Arc::new(AtomicBool::new(false));
        let crosshair_flag = crosshair_ready.clone();
        let thread = thread::spawn(move || {
            let node = std::env::var_os("AFAR_TEST_RENDER_NODE")
                .expect("AFAR_TEST_RENDER_NODE is required");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(node)
                .unwrap();
            let mut graphics = DeviceRenderer::new(DeviceFd::from(OwnedFd::from(file))).unwrap();
            let mut server = WaylandServer::new().unwrap();
            server.publish_output(
                OutputDescription::nested(),
                OutputConfiguration {
                    transform: smithay::utils::Transform::Normal,
                    size: (16, 12).into(),
                    scale: 1.0,
                    location: (0, 0).into(),
                    refresh_millihertz: 60_000,
                },
            );
            server.enable_output_capture();
            server.pointer_motion((4.0, 4.0).into(), InputTime::now());
            let listener = UnixListener::bind(path).unwrap();
            listener.set_nonblocking(true).unwrap();
            ready_tx.send(()).unwrap();
            loop {
                let fd = server.as_fd();
                let mut fds = [
                    PollFd::new(&control, PollFlags::IN),
                    PollFd::new(&listener, PollFlags::IN),
                    PollFd::new(&fd, PollFlags::IN),
                ];
                let timeout = Timespec::try_from(Duration::from_millis(10)).unwrap();
                poll(&mut fds, Some(&timeout)).unwrap();
                if !fds[0].revents().is_empty() {
                    break;
                }
                if !fds[1].revents().is_empty() {
                    server.insert_client(listener.accept().unwrap().0).unwrap();
                }
                while let Ok(event) = input_rx.try_recv() {
                    match event {
                        InputEvent::Click { x, y } => {
                            let now = InputTime::now();
                            server.pointer_motion((x, y).into(), now);
                            server.pointer_button(0x110, ButtonState::Pressed, now);
                            server.pointer_button(0x110, ButtonState::Released, now);
                        }
                        InputEvent::Drag { x0, y0, x1, y1 } => {
                            let now = InputTime::now();
                            server.pointer_motion((x0, y0).into(), now);
                            server.pointer_button(0x110, ButtonState::Pressed, now);
                            server.pointer_motion((x1, y1).into(), now);
                            server.pointer_button(0x110, ButtonState::Released, now);
                        }
                        InputEvent::Escape => {
                            let now = InputTime::now();
                            server.keyboard_key(Keycode::new(1 + 8), KeyState::Pressed, now);
                            server.keyboard_key(Keycode::new(1 + 8), KeyState::Released, now);
                        }
                    }
                }
                server.dispatch().unwrap();
                if matches!(
                    server.cursor_image(),
                    CursorImage::Named(CursorIcon::Crosshair)
                ) {
                    crosshair_flag.store(true, Ordering::Release);
                }
                let capture_output = server.output_identity().unwrap();
                let renderer = graphics.renderer();
                let elements = server
                    .scene_render_elements(
                        renderer,
                        Some(&capture_output),
                        (0, 0).into(),
                        1.0.into(),
                    )
                    .unwrap();
                server.update_capture_damage(&capture_output, &elements, clear);
                let windows = server.sample_window_captures(&capture_output, renderer, None);
                if server.output_capture_pending(&capture_output) {
                    let mut sync = SyncPoint::signaled();
                    let mut capture = OutputCapture::prepare(
                        &mut server,
                        &capture_output,
                        renderer,
                        clear,
                        windows,
                        afar_core::backend::CursorScene {
                            named: None,
                            tablets: &[],
                            image: None,
                        },
                        &mut sync,
                    )
                    .unwrap();
                    sync.wait().unwrap();
                    capture.gpu_ready();
                    let stamp = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                    assert!(
                        capture
                            .completed(
                                &mut server,
                                renderer,
                                Duration::new(stamp.tv_sec as u64, stamp.tv_nsec as u32),
                            )
                            .is_none()
                    );
                }
                server.flush().unwrap();
            }
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        Self {
            stop: Some(stop),
            input_tx,
            crosshair_ready,
            thread: Some(thread),
        }
    }
}

fn isolated_bus(test: &str, guard: &str) -> bool {
    if std::env::var_os(guard).is_some() {
        return false;
    }
    let status = Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(guard, "1")
        .status()
        .expect("dbus-run-session is required");
    assert!(status.success(), "isolated D-Bus test {test} failed");
    true
}

#[test]
#[ignore = "requires dbus-run-session and AFAR_TEST_RENDER_NODE"]
fn screenshot_and_pick_color_portal_capture_png_sample_pixel_and_cancel() {
    const TEST: &str = "screenshot_and_pick_color_portal_capture_png_sample_pixel_and_cancel";
    if isolated_bus(TEST, "AFAR_PORTAL_SCREENSHOT_TEST_CHILD") {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("wayland-0");
    // Distinct known clear color: R=0xe0, G=0x40, B=0x80
    let clear = Color32F::new(0xe0 as f32 / 255.0, 0x40 as f32 / 255.0, 0x80 as f32 / 255.0, 1.0);
    let server = InteractiveServer::new(&socket, clear);

    let log = File::create(dir.path().join("portal.log")).unwrap();
    let _portal = Process(
        Command::new(env!("CARGO_BIN_EXE_afar-portal"))
            .arg("--wayland-socket")
            .arg(&socket)
            .env("XDG_RUNTIME_DIR", dir.path())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    );

    block_on(async {
        let connection = Connection::session().await.unwrap();
        // Act as org.freedesktop.portal.Desktop on this isolated test bus.
        connection
            .request_name("org.freedesktop.portal.Desktop")
            .await
            .unwrap();
        let dbus = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
        let bus_name: zbus::names::BusName<'_> =
            "org.freedesktop.impl.portal.desktop.afar.screencast"
                .try_into()
                .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dbus.name_has_owner(bus_name.clone()).await.unwrap() {
            assert!(Instant::now() < deadline, "afar-portal did not register on D-Bus");
            thread::sleep(Duration::from_millis(10));
        }

        let proxy = Proxy::new(
            &connection,
            "org.freedesktop.impl.portal.desktop.afar.screencast",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.impl.portal.Screenshot",
        )
        .await
        .unwrap();
        assert_eq!(proxy.get_property::<u32>("version").await.unwrap(), 3);
        assert_eq!(
            proxy.get_property::<u32>("AvailableTargets").await.unwrap(),
            7
        );

        // 0. Unsupported target values are rejected with InvalidArgs.
        for bad_target in [0_u32, 3_u32, 8_u32] {
            let handle = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/bad_target_{bad_target}"
            ))
            .unwrap();
            let mut opts = Dict::new();
            opts.insert("target".into(), OwnedValue::from(bad_target));
            let err = proxy
                .call::<_, _, (u32, Dict)>("Screenshot", &(handle, "org.example.App", "", opts))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("InvalidArgs"),
                "expected InvalidArgs for target={bad_target}, got {err}"
            );
        }

        // 1. Non-interactive Screenshot -> PNG file URI with expected pixels.
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/shot1").unwrap();
        let (response, results): (u32, Dict) = proxy
            .call("Screenshot", &(handle, "org.example.App", "", Dict::new()))
            .await
            .unwrap();
        assert_eq!(response, 0);
        let uri = <&str>::try_from(&results["uri"]).unwrap();
        let file_path = PathBuf::from(uri.strip_prefix("file://").unwrap());
        let bytes = fs::read(&file_path).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (16, 12));
        assert!(pixels[0].abs_diff(0xe0) <= 2, "got R={}", pixels[0]);
        assert!(pixels[1].abs_diff(0x40) <= 2, "got G={}", pixels[1]);
        assert!(pixels[2].abs_diff(0x80) <= 2, "got B={}", pixels[2]);
        assert_eq!(pixels[3], 0xff);

        // 2. Interactive PickColor -> click pixel and verify sampled RGB.
        server.crosshair_ready.store(false, Ordering::Release);
        let input_tx = server.input_tx.clone();
        let waiter = {
            let ready = server.crosshair_ready.clone();
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ready.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "crosshair never became active");
                    thread::sleep(Duration::from_millis(5));
                }
                input_tx.send(InputEvent::Click { x: 6.0, y: 5.0 }).unwrap();
            })
        };
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/pick1").unwrap();
        let (response, results): (u32, Dict) = proxy
            .call("PickColor", &(handle, "org.example.App", "", Dict::new()))
            .await
            .unwrap();
        waiter.join().unwrap();
        assert_eq!(response, 0);
        let (r, g, b): (f64, f64, f64) = results["color"].try_clone().unwrap().try_into().unwrap();
        assert!((r - (0xe0 as f64 / 255.0)).abs() <= 0.02, "got r={r}");
        assert!((g - (0x40 as f64 / 255.0)).abs() <= 0.02, "got g={g}");
        assert!((b - (0x80 as f64 / 255.0)).abs() <= 0.02, "got b={b}");

        // 3. Interactive PickColor -> Escape cancels with response code 1.
        server.crosshair_ready.store(false, Ordering::Release);
        let input_tx = server.input_tx.clone();
        let esc_waiter = {
            let ready = server.crosshair_ready.clone();
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ready.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "crosshair never became active for cancel");
                    thread::sleep(Duration::from_millis(5));
                }
                input_tx.send(InputEvent::Escape).unwrap();
            })
        };
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/pick2").unwrap();
        let (response, _): (u32, Dict) = proxy
            .call("PickColor", &(handle, "org.example.App", "", Dict::new()))
            .await
            .unwrap();
        esc_waiter.join().unwrap();
        assert_eq!(response, 1);

        // 4. Screenshot v3 Area (target=4) -> drag region and verify cropped PNG dimensions & pixels.
        server.crosshair_ready.store(false, Ordering::Release);
        let input_tx = server.input_tx.clone();
        let drag_waiter = {
            let ready = server.crosshair_ready.clone();
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ready.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "area crosshair never became active");
                    thread::sleep(Duration::from_millis(5));
                }
                input_tx
                    .send(InputEvent::Drag {
                        x0: 2.0,
                        y0: 3.0,
                        x1: 10.0,
                        y1: 9.0,
                    })
                    .unwrap();
            })
        };
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/area1").unwrap();
        let mut area_opts = Dict::new();
        area_opts.insert("target".into(), OwnedValue::from(4_u32));
        let (response, results): (u32, Dict) = proxy
            .call("Screenshot", &(handle, "org.example.App", "", area_opts))
            .await
            .unwrap();
        drag_waiter.join().unwrap();
        assert_eq!(response, 0);
        let uri = <&str>::try_from(&results["uri"]).unwrap();
        let file_path = PathBuf::from(uri.strip_prefix("file://").unwrap());
        let bytes = fs::read(&file_path).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (8, 6));
        assert!(pixels[0].abs_diff(0xe0) <= 2, "got R={}", pixels[0]);
        assert!(pixels[1].abs_diff(0x40) <= 2, "got G={}", pixels[1]);
        assert!(pixels[2].abs_diff(0x80) <= 2, "got B={}", pixels[2]);
        assert_eq!(pixels[3], 0xff);

        // 5. Screenshot v3 Area (target=4) cancelled by Escape returns code 1.
        server.crosshair_ready.store(false, Ordering::Release);
        let input_tx = server.input_tx.clone();
        let area_esc_waiter = {
            let ready = server.crosshair_ready.clone();
            thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ready.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "area crosshair never became active for cancel");
                    thread::sleep(Duration::from_millis(5));
                }
                input_tx.send(InputEvent::Escape).unwrap();
            })
        };
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/area2").unwrap();
        let mut area_opts = Dict::new();
        area_opts.insert("target".into(), OwnedValue::from(4_u32));
        let (response, _): (u32, Dict) = proxy
            .call("Screenshot", &(handle, "org.example.App", "", area_opts))
            .await
            .unwrap();
        area_esc_waiter.join().unwrap();
        assert_eq!(response, 1);
    });
}
