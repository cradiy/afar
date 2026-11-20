use super::*;
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as ToplevelState,
    utils::Point,
};
use std::{
    os::fd::OwnedFd,
    process::{Child, Command, Stdio},
};

struct Application {
    child: Child,
    client: ClientId,
    directory: tempfile::TempDir,
}

impl Application {
    fn spawn(server: &mut WaylandServer, executable: &std::ffi::OsStr, args: &[&str]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("config/glib-2.0/settings");
        fs::create_dir_all(&settings).unwrap();
        fs::write(
            settings.join("keyfile"),
            "[org/gnome/desktop/wm/preferences]\nbutton-layout=':minimize,maximize,close'\n",
        )
        .unwrap();
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let client = server.insert_client(server_socket).unwrap().id();
        let log = File::create(directory.path().join("stderr")).unwrap();
        let output = File::create(directory.path().join("stdout")).unwrap();
        let child = Command::new(executable)
            .args(args)
            .stdin(Stdio::from(OwnedFd::from(socket)))
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(log))
            .env("WAYLAND_SOCKET", "0")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .env("GDK_BACKEND", "wayland")
            .env("GSK_RENDERER", "cairo")
            .env("GDK_GL", "disable")
            .env("GTK_THEME", "Adwaita")
            .env("GTK_USE_PORTAL", "0")
            .env("NO_AT_BRIDGE", "1")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/no-bus", directory.path().display()),
            )
            .env("XDG_RUNTIME_DIR", directory.path())
            .env("XDG_CONFIG_HOME", directory.path().join("config"))
            .env("XDG_CACHE_HOME", directory.path().join("cache"))
            .env("GSETTINGS_BACKEND", "keyfile")
            .spawn()
            .unwrap();
        Self {
            child,
            client,
            directory,
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(self.directory.path().join("stderr")).unwrap()
    }

    fn input_turn(&mut self, server: &mut WaylandServer, canvas: &mut scene::Canvas) {
        // Keep real gesture edges on separate application input turns. GTK may
        // inspect the device's current state while processing an earlier event.
        let sent = Instant::now();
        self.wait(server, canvas, |_, _| {
            sent.elapsed() >= Duration::from_millis(40)
        });
    }

    #[track_caller]
    fn wait(
        &mut self,
        server: &mut WaylandServer,
        canvas: &mut scene::Canvas,
        ready: impl Fn(&WaylandServer, &[u32]) -> bool,
    ) -> Vec<u32> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            server.dispatch().unwrap();
            let pending: Vec<_> = server
                .windows()
                .filter(|w| w.is_mapped() && w.location().is_none())
                .map(|w| w.id().clone())
                .collect();
            for id in pending {
                server.place_window(&id, (30, 30).into());
            }
            let pixels = canvas.draw_frame(server);
            if ready(server, &pixels) {
                return pixels;
            }
            assert!(
                Instant::now() < deadline,
                "application condition timed out; windows: {:?}; {}",
                server
                    .windows()
                    .map(|w| (w.title(), w.is_mapped(), w.geometry(), w.location()))
                    .collect::<Vec<_>>(),
                self.log()
            );
            let fd = server.as_fd();
            poll(
                &mut [PollFd::new(&fd, PollFlags::IN)],
                Some(&Timespec::try_from(Duration::from_millis(16)).unwrap()),
            )
            .unwrap();
        }
    }
}

impl Drop for Application {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap();
        }
        self.child.wait().unwrap();
    }
}

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1024, 768).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
    server
}

#[test]
#[ignore = "requires AFAR_ZENITY_EXECUTABLE; run with --test-threads=1"]
fn installed_gtk_entry_accepts_keyboard_text_and_a_pointer_confirmation() {
    let executable =
        std::env::var_os("AFAR_ZENITY_EXECUTABLE").expect("set AFAR_ZENITY_EXECUTABLE");
    let mut server = server();
    let mut canvas = scene::Canvas::new((1024, 768), (0, 0), 1.);
    let mut app = Application::spawn(
        &mut server,
        &executable,
        &[
            "--entry",
            "--title=Afar input acceptance",
            "--text=Enter text and confirm with the pointer",
            "--width=480",
        ],
    );
    let client = app.client.clone();
    app.wait(&mut server, &mut canvas, |server, _| {
        server
            .windows()
            .any(|w| w.is_mapped() && w.surface().client().unwrap().id() == client)
    });
    let id = server
        .windows()
        .find(|w| w.is_mapped() && w.surface().client().unwrap().id() == client)
        .unwrap()
        .id()
        .clone();
    assert!(server.set_keyboard_focus(Some(&id)));
    server.flush().unwrap();
    let initial = app.wait(&mut server, &mut canvas, |server, _| {
        server
            .window(&id)
            .unwrap()
            .native()
            .unwrap()
            .with_cached_state(|state| {
                state.last_acked.as_ref().is_some_and(|configure| {
                    configure.state.states.contains(ToplevelState::Activated)
                })
            })
    });
    for code in [18u32, 38, 30, 19, 30] {
        for state in [KeyState::Pressed, KeyState::Released] {
            server.keyboard_key((code + 8).into(), state, InputTime::now());
        }
    }
    app.wait(&mut server, &mut canvas, |_, pixels| pixels != initial);
    let window = server.window(&id).unwrap();
    let location = window.location().unwrap();
    let size = window.geometry().unwrap().size;
    server.pointer_motion(
        (
            f64::from(location.x + size.w - 50),
            f64::from(location.y + size.h - 25),
        )
            .into(),
        InputTime::now(),
    );
    for state in [ButtonState::Pressed, ButtonState::Released] {
        server.pointer_button(0x110, state, InputTime::now());
    }
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).is_none()
    });
    assert!(app.child.wait().unwrap().success(), "{}", app.log());
    assert_eq!(
        fs::read_to_string(app.directory.path().join("stdout")).unwrap(),
        "afar\n"
    );
    assert!(
        server
            .windows()
            .all(|w| w.surface().client().unwrap().id() != client)
    );
}

#[test]
#[ignore = "requires AFAR_GTK3_DEMO_EXECUTABLE; run with --test-threads=1"]
fn installed_gtk_menus_release_grabs_and_restore_window_input_after_escape() {
    let executable =
        std::env::var_os("AFAR_GTK3_DEMO_EXECUTABLE").expect("set AFAR_GTK3_DEMO_EXECUTABLE");
    let mut server = server();
    let mut canvas = scene::Canvas::new((1024, 768), (0, 0), 1.);
    let mut app = Application::spawn(&mut server, &executable, &["--run=menus"]);
    app.wait(&mut server, &mut canvas, |server, _| {
        server
            .windows()
            .any(|w| w.is_mapped() && w.title().as_deref() == Some("Menus"))
    });
    let id = server
        .windows()
        .find(|w| w.is_mapped() && w.title().as_deref() == Some("Menus"))
        .unwrap()
        .id()
        .clone();
    assert!(server.set_keyboard_focus(Some(&id)));
    server.raise_window(&id);
    server.flush().unwrap();
    for _ in 0..2 {
        for code in [68, 108] {
            for state in [KeyState::Pressed, KeyState::Released] {
                server.keyboard_key((code + 8u32).into(), state, InputTime::now());
            }
        }
        app.wait(&mut server, &mut canvas, |server, _| {
            server.popups().any(|popup| popup.is_mapped()) && server.state.popup_grab.is_some()
        });
        assert!(server.pointer_grabbed());
        for state in [KeyState::Pressed, KeyState::Released] {
            server.keyboard_key(9u32.into(), state, InputTime::now());
        }
        app.wait(&mut server, &mut canvas, |server, _| {
            server.popups().all(|popup| !popup.is_mapped()) && server.state.popup_grab.is_none()
        });
        assert!(!server.pointer_grabbed());
        assert_eq!(server.keyboard_focus(), Some(&id));
    }
    let window = server.window(&id).unwrap();
    let location = window.location().unwrap();
    let size = window.geometry().unwrap().size;
    // Click the first GTK menu, including its release, before processing the
    // client's popup request. This also covers an application that responds late.
    server.pointer_motion(
        (f64::from(location.x + 20), f64::from(location.y + 60)).into(),
        InputTime::now(),
    );
    for state in [ButtonState::Pressed, ButtonState::Released] {
        server.pointer_button(0x110, state, InputTime::now());
    }
    app.wait(&mut server, &mut canvas, |server, _| {
        server.popups().any(|popup| popup.is_mapped()) && server.state.popup_grab.is_some()
    });
    server.pointer_motion((900., 700.).into(), InputTime::now());
    for state in [ButtonState::Pressed, ButtonState::Released] {
        server.pointer_button(0x110, state, InputTime::now());
    }
    app.wait(&mut server, &mut canvas, |server, _| {
        server.popups().all(|popup| !popup.is_mapped()) && server.state.popup_grab.is_none()
    });
    assert!(!server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&id));
    server.pointer_motion(
        (
            f64::from(location.x + size.w - 18),
            f64::from(location.y + 17),
        )
            .into(),
        InputTime::now(),
    );
    for state in [ButtonState::Pressed, ButtonState::Released] {
        server.pointer_button(0x110, state, InputTime::now());
    }
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).is_none()
    });
}

#[test]
#[ignore = "requires AFAR_GTK3_DEMO_EXECUTABLE; run with --test-threads=1"]
fn installed_gtk_titlebar_and_resize_handles_drive_window_geometry_and_modes() {
    let executable =
        std::env::var_os("AFAR_GTK3_DEMO_EXECUTABLE").expect("set AFAR_GTK3_DEMO_EXECUTABLE");
    let mut server = server();
    let mut canvas = scene::Canvas::new((1024, 768), (0, 0), 1.);
    let mut app = Application::spawn(&mut server, &executable, &[]);
    app.wait(&mut server, &mut canvas, |server, _| {
        server.windows().any(|window| window.is_mapped())
    });
    let id = server
        .windows()
        .find(|window| window.is_mapped())
        .unwrap()
        .id()
        .clone();
    assert!(server.activate_window(&id));
    app.wait(&mut server, &mut canvas, |server, _| {
        server
            .window(&id)
            .unwrap()
            .native()
            .unwrap()
            .with_cached_state(|state| {
                state.last_acked.as_ref().is_some_and(|configure| {
                    configure.state.states.contains(ToplevelState::Activated)
                })
            })
    });
    let initial = server.window(&id).unwrap().location().unwrap();
    let size = server.window(&id).unwrap().geometry().unwrap().size;
    let title = (initial + Point::from((size.w / 2, 18))).to_f64();
    server.pointer_motion(title, InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    app.input_turn(&mut server, &mut canvas);
    server.pointer_motion(title + Point::from((20., 0.)), InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window_interacting()
    });
    server.pointer_motion(title + Point::from((70., 55.)), InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).unwrap().location() != Some(initial)
    });
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        !server.window_interacting() && !server.pointer_grabbed()
    });
    let moved = server.window(&id).unwrap().location().unwrap();
    assert_eq!(moved, initial + Point::from((50, 55)));
    let corner = (moved + Point::from((size.w + 3, size.h + 3))).to_f64();
    assert_eq!(server.window_under(corner).unwrap().window, id);
    server.pointer_motion(corner, InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        server.cursor_image()
            == &crate::wayland::CursorImage::Named(smithay::input::pointer::CursorIcon::SeResize)
    });
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).unwrap().is_resizing()
    });
    server.pointer_motion(corner + Point::from((40., 25.)), InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        let actual = server.window(&id).unwrap().geometry().unwrap().size;
        actual.w > size.w && actual.h > size.h
    });
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        !server.window_interacting() && !server.window(&id).unwrap().is_resizing()
    });
    let resized = server.window(&id).unwrap().geometry().unwrap().size;
    assert_eq!(server.window(&id).unwrap().location(), Some(moved));
    for target in [
        crate::wayland::WindowMode::Maximized,
        crate::wayland::WindowMode::Normal,
    ] {
        // Start a fresh gesture after GTK's default 400 ms multi-click timeout;
        // the preceding resize and each double-click are independent actions.
        let previous = Instant::now();
        app.wait(&mut server, &mut canvas, |_, _| {
            previous.elapsed() >= Duration::from_millis(500)
        });
        let window = server.window(&id).unwrap();
        let position = (window.location().unwrap()
            + Point::from((window.geometry().unwrap().size.w / 2, 18)))
        .to_f64();
        server.pointer_motion(position, InputTime::now());
        for _ in 0..2 {
            for state in [ButtonState::Pressed, ButtonState::Released] {
                server.pointer_button(0x110, state, InputTime::now());
                app.input_turn(&mut server, &mut canvas);
            }
        }
        app.wait(&mut server, &mut canvas, |server, _| {
            let window = server.window(&id).unwrap();
            window.mode() == target && !window.is_changing_mode()
        });
    }
    assert_eq!(server.window(&id).unwrap().location(), Some(moved));
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        resized
    );
    assert!(!server.pointer_grabbed());
    assert!(server.close_window(&id));
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).is_none()
    });
}

#[test]
#[ignore = "requires AFAR_GTK3_DEMO_EXECUTABLE; run with --test-threads=1"]
fn installed_gtk_titlebar_buttons_and_maximized_tile_drag_share_window_state() {
    let executable =
        std::env::var_os("AFAR_GTK3_DEMO_EXECUTABLE").expect("set AFAR_GTK3_DEMO_EXECUTABLE");
    let mut server = server();
    let mut canvas = scene::Canvas::new((1024, 768), (0, 0), 1.);
    let mut app = Application::spawn(&mut server, &executable, &[]);
    app.wait(&mut server, &mut canvas, |server, _| {
        server.windows().any(|w| w.is_mapped())
    });
    let id = server
        .windows()
        .find(|w| w.is_mapped())
        .unwrap()
        .id()
        .clone();
    assert!(server.activate_window(&id));
    let floating = server.window(&id).unwrap().floating_geometry();
    let slot = smithay::utils::Rectangle::new((200, 100).into(), (780, 640).into());
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![crate::wayland::WindowPlacement::Tiled {
                target,
                geometry: slot,
            }]
        })
        .unwrap();
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window_pending(&id).is_none()
    });
    for mode in [
        crate::wayland::WindowMode::Maximized,
        crate::wayland::WindowMode::Normal,
    ] {
        let window = server.window(&id).unwrap();
        let size = window.geometry().unwrap().size;
        let button = (window.location().unwrap() + Point::from((size.w - 64, 24))).to_f64();
        server.pointer_motion(button, InputTime::now());
        app.input_turn(&mut server, &mut canvas);
        for state in [ButtonState::Pressed, ButtonState::Released] {
            server.pointer_button(0x110, state, InputTime::now());
            app.input_turn(&mut server, &mut canvas);
        }
        app.wait(&mut server, &mut canvas, |server, _| {
            let window = server.window(&id).unwrap();
            window.mode() == mode && !window.is_changing_mode()
        });
    }
    assert_eq!(server.window(&id).unwrap().location(), Some(slot.loc));
    assert_eq!(server.window(&id).unwrap().floating_geometry(), floating);
    assert!(server.change_window_mode(&id, crate::wayland::WindowModeAction::SetMaximized(true)));
    app.wait(&mut server, &mut canvas, |server, _| {
        !server.window(&id).unwrap().is_changing_mode()
    });
    let title = Point::from((512., 18.));
    server.pointer_motion(title, InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    app.input_turn(&mut server, &mut canvas);
    server.pointer_motion(title + Point::from((20., 0.)), InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window_interacting()
    });
    server.pointer_motion(title + Point::from((70., 55.)), InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        let window = server.window(&id).unwrap();
        window.mode() == crate::wayland::WindowMode::Normal && !window.is_changing_mode()
    });
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    app.wait(&mut server, &mut canvas, |server, _| {
        !server.window_interacting()
    });
    assert_eq!(server.window(&id).unwrap().tiled_geometry(), Some(slot));
    assert_eq!(server.window(&id).unwrap().floating_geometry(), floating);
    assert_ne!(server.window(&id).unwrap().location(), Some(slot.loc));
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![crate::wayland::WindowPlacement::Tiled {
                target,
                geometry: slot,
            }]
        })
        .unwrap();
    let button = (slot.loc + Point::from((slot.size.w - 104, 24))).to_f64();
    server.pointer_motion(button, InputTime::now());
    app.input_turn(&mut server, &mut canvas);
    for state in [ButtonState::Pressed, ButtonState::Released] {
        server.pointer_button(0x110, state, InputTime::now());
        app.input_turn(&mut server, &mut canvas);
    }
    app.wait(&mut server, &mut canvas, |server, _| {
        server.window(&id).unwrap().is_minimized()
    });
    assert!(server.keyboard_focus().is_none());
    assert!(server.activate_window(&id));
    app.wait(&mut server, &mut canvas, |server, _| {
        !server.window(&id).unwrap().is_minimized()
    });
    assert_eq!(server.window(&id).unwrap().location(), Some(slot.loc));
    assert_eq!(server.window(&id).unwrap().tiled_geometry(), Some(slot));
}
