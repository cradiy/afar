use super::*;
use crate::{
    config::{FileSelection, reload::ReloadSource},
    control::Observations,
};
use afar_control::{Client as ControlClient, Endpoint, Source, Value, json};
use afar_protocols::appmenu::client::{
    org_kde_kwin_appmenu::OrgKdeKwinAppmenu, org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager,
};
use calloop::EventLoop;
use std::{cell::RefCell, rc::Rc, sync::mpsc, thread};

delegate_noop!(Probe: OrgKdeKwinAppmenuManager);
delegate_noop!(Probe: OrgKdeKwinAppmenu);

fn receive(loop_: &mut EventLoop<()>, messages: &mpsc::Receiver<Value>) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match messages.try_recv() {
            Ok(value) => return value,
            Err(mpsc::TryRecvError::Disconnected) => panic!("AppMenu subscriber disconnected"),
            Err(mpsc::TryRecvError::Empty) => (),
        }
        assert!(Instant::now() < deadline, "AppMenu subscription stalled");
        loop_.dispatch(Duration::from_millis(20), &mut ()).unwrap();
    }
}

#[test]
fn app_menu_updates_share_the_snapshot_and_subscription_window_record() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
    let socket = endpoint.path().to_owned();
    let source = Source::new(endpoint).unwrap();
    let mut server = WaylandServer::new().unwrap();
    let observations = Rc::new(RefCell::new(Observations::new(
        &mut server,
        source.publisher(),
    )));
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut native = Client::new(&mut server);
    let window = native.window(&mut server, (160, 120));
    let menu = native.probe.app_menus.as_ref().unwrap().create(
        &window.surface,
        &native.queue.handle(),
        (),
    );
    menu.set_address("org.example.Initial".into(), "/InitialMenu".into());
    native.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    observations
        .borrow_mut()
        .sync(&mut server, &policy, &reload)
        .unwrap();
    let model = observations.clone();
    let mut loop_ = EventLoop::<()>::try_new().unwrap();
    loop_
        .handle()
        .insert_source(source, move |incoming, _, _| {
            let afar_control::Incoming {
                request,
                mut responder,
            } = incoming;
            match request.method.as_str() {
                "events.subscribe" => responder.subscribe().unwrap(),
                "state.get" => (),
                _ => panic!("unexpected AppMenu test request"),
            }
            responder.respond(Ok(model.borrow().snapshot()))
        })
        .unwrap();
    let (send, messages) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut client = ControlClient::connect(&socket).unwrap();
        let mut queries = ControlClient::connect(&socket).unwrap();
        send.send(client.subscribe().unwrap()).unwrap();
        for _ in 0..2 {
            let event = client.next_event().unwrap();
            send.send(json!({"revision":event.revision,"changes":event.changes}))
                .unwrap();
            send.send(queries.call("state.get", json!({})).unwrap())
                .unwrap();
        }
    });
    let initial = receive(&mut loop_, &messages);
    let id = initial["windows"][0]["id"].clone();
    assert_eq!(
        initial["windows"][0]["app_menu"],
        json!({"service_name":"org.example.Initial","object_path":"/InitialMenu"})
    );
    menu.set_address("org.example.MenuApp".into(), "/MenuBar".into());
    native.sync(&mut server);
    observations
        .borrow_mut()
        .sync(&mut server, &policy, &reload)
        .unwrap();
    let event = receive(&mut loop_, &messages);
    let snapshot = receive(&mut loop_, &messages);
    assert_eq!(event["revision"], snapshot["revision"]);
    assert_eq!(
        event["changes"],
        json!([{"type":"window.upsert","window":snapshot["windows"][0]}])
    );
    assert_eq!(snapshot["windows"][0]["id"], id);
    assert_eq!(snapshot["focused_window"], initial["focused_window"]);
    assert_eq!(
        snapshot["windows"][0]["geometry"],
        initial["windows"][0]["geometry"]
    );
    assert_eq!(
        snapshot["windows"][0]["app_menu"],
        json!({"service_name":"org.example.MenuApp","object_path":"/MenuBar"})
    );

    menu.release();
    native.sync(&mut server);
    observations
        .borrow_mut()
        .sync(&mut server, &policy, &reload)
        .unwrap();
    let event = receive(&mut loop_, &messages);
    let snapshot = receive(&mut loop_, &messages);
    assert_eq!(event["revision"], snapshot["revision"]);
    assert_eq!(
        event["changes"],
        json!([{"type":"window.upsert","window":snapshot["windows"][0]}])
    );
    assert_eq!(snapshot["windows"][0]["id"], id);
    assert!(snapshot["windows"][0]["app_menu"].is_null());
    worker.join().unwrap();
}
