use super::*;
use afar_protocols::xdg_session_management::client::{
    xdg_session_manager_v1::Reason,
    xdg_session_v1::{self as session, XdgSessionV1},
    xdg_toplevel_session_v1::{self as toplevel, XdgToplevelSessionV1},
};

pub(super) use afar_protocols::xdg_session_management::client::xdg_session_manager_v1::XdgSessionManagerV1;

delegate_noop!(Probe: XdgSessionManagerV1);

impl Dispatch<XdgSessionV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &XdgSessionV1,
        event: session::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            session::Event::Created { session_id } => probe.session_id = Some(session_id),
            session::Event::Restored => probe.session_restored = true,
            _ => (),
        }
    }
}

impl Dispatch<XdgToplevelSessionV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &XdgToplevelSessionV1,
        event: toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let toplevel::Event::Restored = event {
            assert!(
                probe.configured_sizes.is_empty(),
                "restore must precede initial configure"
            );
            probe.toplevel_restored = true;
        }
    }
}

#[test]
fn native_floating_window_recovers_from_persisted_session_after_server_replacement() {
    let storage = tempfile::tempdir().unwrap();
    let size = (188, 117);
    let location = (58, 120);
    let session_id = {
        let mut server = WaylandServer::new().unwrap();
        server.enable_session_management(storage.path()).unwrap();
        output(&mut server, (800, 600), 1.);
        let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
        let mut client = Client::new(&mut server);
        let queue = client.queue.handle();
        let session =
            client
                .probe
                .sessions
                .as_ref()
                .unwrap()
                .get_session(Reason::Launch, None, &queue, ());
        let window = client.window_with(&mut server, size, |top| {
            session.add_toplevel(top, "editor".into(), &queue, ());
        });
        policy.reconcile_windows(&mut server, true);
        assert!(server.place_window(&window.id, location.into()));
        assert!(!client.probe.toplevel_restored);
        let session_id = client.probe.session_id.take().unwrap();
        server.shutdown().unwrap();
        session_id
    };

    let mut server = WaylandServer::new().unwrap();
    server.enable_session_management(storage.path()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    let mut client = Client::new(&mut server);
    let queue = client.queue.handle();
    let session = client.probe.sessions.as_ref().unwrap().get_session(
        Reason::Recover,
        Some(session_id),
        &queue,
        (),
    );
    let window = client.window_with(&mut server, size, |top| {
        session.restore_toplevel(top, "editor".into(), &queue, ());
    });
    assert!(client.probe.session_restored);
    assert!(client.probe.toplevel_restored);
    assert_eq!(
        client.probe.configured_sizes[&window.top.id().protocol_id()],
        size
    );
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some(location.into())
    );
    assert_eq!(server.keyboard_focus(), Some(&window.id));
}
