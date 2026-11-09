use std::process::ExitCode;

#[path = "nested_retirement/client.rs"]
mod client;
#[path = "../src/commands/mod.rs"]
mod commands;
#[path = "../src/policy/mod.rs"]
#[allow(dead_code, unused_imports)]
mod policy;
#[path = "../src/services.rs"]
#[allow(unused_imports)]
mod services;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

mod session {
    include!("../src/session.rs");

    pub(super) fn verify() {
        use smithay::{
            backend::renderer::{damage::Error, gles::GlesError},
            reexports::wayland_server::Resource,
        };

        let event_loop = EventLoop::<Session>::try_new().unwrap();
        let handle = event_loop.handle();
        let mut server = WaylandServer::new().unwrap();
        let policy = crate::policy::FloatingPolicy::new(&mut server).unwrap();
        let mut client = crate::client::Client::new(&mut server);
        let (output, _events) = NestedOutput::new(
            WindowAttributes::default()
                .with_title("Elara nested retirement regression")
                .with_surface_size(PhysicalSize::new(128, 96)),
        )
        .unwrap();
        let wayland = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, _| {
            Ok(PostAction::Continue)
        });
        let registration = handle.register_dispatcher(wayland.clone()).unwrap();
        let mut session = Session {
            handle,
            signal: event_loop.get_signal(),
            in_flight: None,
            failed_frame: None,
            input_method: None,
            shell: None,
            failure: None,
            paced_callbacks: Vec::new(),
            closing: false,
            host_focused: false,
            host_cursor: None,
            policy,
            registration,
            wayland,
            schedule: OutputSchedule::new(),
            output,
        };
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
}

fn main() -> ExitCode {
    assert_eq!(
        std::env::var("ELARA_NATIVE_GUEST").as_deref(),
        Ok("1"),
        "run inside the isolated native guest"
    );
    // Keep the production entry point in this binary's reachability graph; the
    // regression below exercises its private frame failure and retirement paths.
    let _ = session::run;
    session::verify();
    ExitCode::SUCCESS
}
