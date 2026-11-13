use std::process::ExitCode;

#[path = "nested_retirement/client.rs"]
mod client;
#[path = "../src/commands/mod.rs"]
mod commands;
#[path = "../src/config/mod.rs"]
#[allow(dead_code, unused_imports)]
mod config;
#[path = "../src/control.rs"]
#[allow(dead_code)]
mod control;
#[path = "../src/cursor.rs"]
#[allow(dead_code)]
mod cursor;
#[path = "../src/global_shortcuts.rs"]
mod global_shortcuts;
#[path = "../src/launch/mod.rs"]
#[allow(dead_code, unused_imports)]
mod launch;
#[path = "../src/policy/mod.rs"]
#[allow(dead_code, unused_imports)]
mod policy;
#[path = "../src/portal/mod.rs"]
mod portal;
#[path = "../src/startup.rs"]
mod startup;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

mod session {
    include!("../src/session.rs");

    fn create() -> (
        EventLoop<'static, Session>,
        Session,
        crate::client::Client,
        smithay::backend::winit::WinitEventLoop,
    ) {
        let event_loop = EventLoop::<Session>::try_new().unwrap();
        let handle = event_loop.handle();
        let mut server = WaylandServer::new().unwrap();
        let observations =
            crate::control::Observations::new(&mut server, afar_control::Publisher::new().unwrap());
        let policy =
            crate::policy::DesktopPolicy::new(&mut server, crate::config::Settings::defaults())
                .unwrap();
        let client = crate::client::Client::new(&mut server);
        let (output, events) = NestedOutput::new(
            WindowAttributes::default()
                .with_title("Afar nested retirement regression")
                .with_surface_size(PhysicalSize::new(128, 96)),
        )
        .unwrap();
        let wayland = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, _| {
            Ok(PostAction::Continue)
        });
        let registration = handle.register_dispatcher(wayland.clone()).unwrap();
        let selection = crate::config::FileSelection::resolve(Some(
            std::env::temp_dir().join(format!("afar-retirement-{}.kdl", std::process::id())),
        ))
        .unwrap();
        let configuration = Dispatcher::new(
            crate::config::reload::ReloadSource::new(selection).unwrap(),
            |_, _, _: &mut Session| Ok(()),
        );
        let launcher = Dispatcher::new(
            crate::launch::Launcher::new(
                std::env::temp_dir()
                    .join(format!("afar-retirement-{}.wayland", std::process::id())),
                std::env::temp_dir()
                    .join(format!("afar-retirement-{}.control", std::process::id())),
            )
            .unwrap(),
            |event, _, session: &mut Session| {
                crate::launch::complete(&session.handle, event, &session.observations)
            },
        );
        handle.register_dispatcher(launcher.clone()).unwrap();
        let session = Session {
            launcher,
            handle,
            signal: event_loop.get_signal(),
            in_flight: None,
            failed_frame: None,
            failure: None,
            paced_callbacks: Vec::new(),
            closing: false,
            control_token: None,
            observations,
            host_focused: false,
            host_cursor: None,
            capture_cursor: None,
            capture_cursor_timer: None,
            policy,
            configuration,
            registration,
            wayland,
            schedule: OutputSchedule::new(),
            output,
        };
        (event_loop, session, client, events)
    }

    pub(super) fn verify() {
        use smithay::{
            backend::renderer::{damage::Error, gles::GlesError},
            reexports::wayland_server::Resource,
        };

        let (event_loop, mut session, mut client, _events) = create();
        let elements = {
            let mut source = session.wayland.as_source_mut();
            let server = source.server_mut();
            let id = server.surfaces().next().unwrap().id();
            let element = server
                .surface_render_element(&id, session.output.renderer(), (0., 0.).into())
                .unwrap()
                .unwrap();
            client.destroy_surface(server);
            assert_eq!(client.releases(), 0);
            vec![SceneElement::Surface(element)]
        };
        let queued = session
            .output
            .render(&elements, Color32F::new(0., 0., 0., 1.))
            .unwrap()
            .unwrap();
        assert!(queued.submitted);
        // Real GLES work has been queued. Inject a missing-completion failure
        // at the owner boundary instead of depending on a driver fault.
        let failure = NestedRenderError::Render(Error::Rendering(GlesError::SyncInterrupted));
        assert!(session.render_failed(failure, elements).is_err());
        client.sync(session.wayland.as_source_mut().server_mut());
        assert_eq!(
            client.releases(),
            0,
            "unfenced draw failure released its scene before quiescence"
        );
        session.close();
        session.retire_frame().unwrap();
        assert!(
            queued.sync.is_reached(),
            "retirement returned before GLES work completed"
        );
        client.sync(session.wayland.as_source_mut().server_mut());
        assert_eq!(client.releases(), 1);
        drop(session);
        drop(event_loop);
        println!(
            "nested retirement: a missing completion point retains the destroyed surface's buffer until renderer quiescence and releases it once"
        );
    }

    #[derive(Debug)]
    struct FailedFence(SyncPoint);

    impl smithay::backend::renderer::sync::Fence for FailedFence {
        fn is_signaled(&self) -> bool {
            self.0.is_reached()
        }
        fn wait(&self) -> std::result::Result<(), smithay::backend::renderer::sync::Interrupted> {
            self.0.wait()
        }
        fn is_exportable(&self) -> bool {
            self.0.is_exportable()
        }
        fn export(&self) -> Option<std::os::fd::OwnedFd> {
            self.0.export()
        }
        fn completion_result(&self, native: Option<std::os::fd::BorrowedFd<'_>>) -> io::Result<()> {
            // Retire real GLES work, then inject an execution failure at the
            // result boundary rather than resetting the guest's graphics device.
            self.0.completion_result(native)?;
            Err(io::Error::from_raw_os_error(
                rustix::io::Errno::IO.raw_os_error(),
            ))
        }
    }

    pub(super) fn failed_completion() {
        use smithay::reexports::wayland_server::Resource;
        use std::time::Instant;

        let (mut event_loop, mut session, mut client, _events) = create();
        client.request_frame(session.wayland.as_source_mut().server_mut());
        let (id, elements) = {
            let mut source = session.wayland.as_source_mut();
            let server = source.server_mut();
            let id = server.surfaces().next().unwrap().id();
            let element = server
                .surface_render_element(&id, session.output.renderer(), (0., 0.).into())
                .unwrap()
                .unwrap();
            (id, vec![SceneElement::Surface(element)])
        };
        let queued = session
            .output
            .render(&elements, Color32F::new(0., 0., 0., 1.))
            .unwrap()
            .unwrap();
        assert!(queued.submitted);
        let callbacks = session
            .wayland
            .as_source_ref()
            .server()
            .capture_frame_callbacks(&id, &queued.states);
        assert!(session.schedule.begin_frame());
        session
            .retain_frame(
                FailedFence(queued.sync.clone()).into(),
                Frame {
                    _elements: elements,
                    callbacks: vec![callbacks],
                    visibility: None,
                    submitted: true,
                    animating: false,
                    capture: None,
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while session.failure.is_none() {
            assert!(
                Instant::now() < deadline,
                "failed execution advanced as a successful frame"
            );
            event_loop
                .dispatch(Duration::from_millis(20), &mut session)
                .unwrap();
        }
        assert_eq!(
            session
                .failure
                .as_ref()
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(rustix::io::Errno::IO.raw_os_error())
        );
        assert!(session.closing);
        assert!(session.in_flight.is_none());
        client.sync(session.wayland.as_source_mut().server_mut());
        assert_eq!(
            client.frames(),
            0,
            "failed work sent a success pacing callback"
        );
        assert!(queued.sync.is_reached());
        // Cancelling the failed snapshot leaves the real client's callback
        // pending; a later successful presentation can still acknowledge it.
        {
            let mut source = session.wayland.as_source_mut();
            let server = source.server_mut();
            let callbacks = server.capture_frame_callbacks(&id, &queued.states);
            assert_eq!(server.send_frame_callbacks(callbacks, Duration::ZERO), 1);
            client.sync(server);
            assert_eq!(client.frames(), 1);
            client.destroy_surface(server);
            assert_eq!(client.releases(), 1);
        }
        drop(session);
        drop(event_loop);
        println!(
            "nested retirement: failed GPU execution retires its resources, closes the session and leaves pacing unacknowledged"
        );
    }
}

fn main() -> ExitCode {
    assert_eq!(
        std::env::var("AFAR_NATIVE_GUEST").as_deref(),
        Ok("1"),
        "run inside the isolated native guest"
    );
    // Keep the production entry point in this binary's reachability graph; the
    // regression below exercises its private frame failure and retirement paths.
    let _ = session::run;
    if std::env::var_os("AFAR_NESTED_FAILED_COMPLETION_TEST").is_some() {
        session::failed_completion();
    } else {
        session::verify();
        // Winit permits only one event loop per process, including after drop.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("AFAR_NESTED_FAILED_COMPLETION_TEST", "1")
            .status()
            .unwrap();
        assert!(status.success(), "failed-completion regression: {status}");
    }
    ExitCode::SUCCESS
}
