use super::*;
use crate::{
    config::{FileSelection, reload::ReloadSource},
    control::{Observations, snapshot},
};
use elara_control::{Value, json};

fn read(
    observations: &mut Observations,
    server: &WaylandServer,
    policy: &FloatingPolicy,
    reload: &ReloadSource,
) -> Value {
    observations.publish(snapshot(server, policy, reload))
}

#[test]
fn snapshots_preserve_mapped_identity_order_parent_visibility_and_remapping() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut observations = Observations::default();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, Settings::defaults()).unwrap();
    let empty = read(&mut observations, &server, &policy, &reload);
    assert_eq!(empty["revision"], "1");
    assert_eq!(empty["windows"], json!([]));
    assert!(empty["output"].is_null());
    output(&mut server, (1200, 900), 1.5);
    let mut client = Client::new(&mut server);
    let parent = client.window(&mut server, (160, 120));
    let child = client.window(&mut server, (80, 60));
    child.top.set_parent(Some(&parent.top));
    child.top.set_title("Child".into());
    child.top.set_app_id("snapshot.test".into());
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    server.place_window(&parent.id, (10, 20).into());
    server.place_window(&child.id, (30, 40).into());
    let before = read(&mut observations, &server, &policy, &reload);
    assert_eq!(before["revision"], "2");
    assert_eq!(
        before["output"],
        json!({"name":"elara-nested-0","x":0,"y":0,"pixel_width":1200,"pixel_height":900,"scale":1.5})
    );
    let parent_handle = before["windows"][0]["id"].clone();
    let child_handle = before["windows"][1]["id"].clone();
    assert_eq!(before["focused_window"], child_handle);
    assert_eq!(
        before["windows"][1],
        json!({
            "id":child_handle,"backend":"wayland","title":"Child","app_id":"snapshot.test",
            "parent":parent_handle,"geometry":{"x":30,"y":40,"width":80,"height":60},
            "mode":"normal","minimized":false,"minimized_requested":false,"pending":null
        })
    );
    assert_eq!(read(&mut observations, &server, &policy, &reload), before);
    assert!(server.set_window_minimized(&parent.id, true));
    let hidden = read(&mut observations, &server, &policy, &reload);
    assert_eq!(hidden["windows"][0]["id"], parent_handle);
    assert_eq!(hidden["windows"][1]["id"], child_handle);
    assert_eq!(hidden["windows"][0]["minimized_requested"], true);
    assert_eq!(hidden["windows"][1]["minimized"], true);
    assert_eq!(hidden["windows"][1]["minimized_requested"], false);
    assert!(server.set_window_minimized(&child.id, false));
    child.surface.attach(None, 0, 0);
    child.surface.commit();
    client.sync(&mut server);
    let unmapped = read(&mut observations, &server, &policy, &reload);
    assert_eq!(unmapped["windows"].as_array().unwrap().len(), 1);
    child.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &child.surface, (90, 70));
    policy.reconcile_windows(&mut server, true);
    let remapped = read(&mut observations, &server, &policy, &reload);
    assert_eq!(remapped["windows"][0]["id"], parent_handle);
    assert_ne!(remapped["windows"][1]["id"], child_handle);
    assert!(remapped["windows"][1]["parent"].is_null());
    child.top.destroy();
    child._xdg.destroy();
    child.surface.destroy();
    client.sync(&mut server);
    server.remove_output();
    let removed = read(&mut observations, &server, &policy, &reload);
    assert_eq!(removed["windows"].as_array().unwrap().len(), 1);
    assert!(removed["output"].is_null());
}

#[test]
fn snapshots_separate_coalesced_intent_acknowledgement_and_committed_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (20, 30).into());
    assert!(server.resize_window(&window.id, (10, 5).into()));
    assert!(server.resize_window(&window.id, (20, 5).into()));
    let pending = snapshot(&server, &policy, &reload);
    assert_eq!(
        pending["windows"][0]["geometry"],
        json!({"x":20,"y":30,"width":100,"height":80})
    );
    assert_eq!(
        pending["windows"][0]["pending"],
        json!({"mode":"normal","size":{"width":130,"height":90}})
    );
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &policy, &reload),
        pending,
        "ack alone changed committed state"
    );
    client.commit(&mut server, &window.surface, (110, 85));
    assert_eq!(
        snapshot(&server, &policy, &reload)["windows"][0]["pending"],
        pending["windows"][0]["pending"]
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (130, 90));
    assert!(snapshot(&server, &policy, &reload)["windows"][0]["pending"].is_null());
    assert!(server.change_window_mode(
        &window.id,
        elara_core::wayland::WindowModeAction::SetMaximized(true)
    ));
    client.sync(&mut server);
    assert!(server.change_window_mode(
        &window.id,
        elara_core::wayland::WindowModeAction::ToggleFullscreen
    ));
    let mode_pending = snapshot(&server, &policy, &reload);
    assert_eq!(mode_pending["windows"][0]["mode"], "normal");
    assert_eq!(mode_pending["windows"][0]["geometry"]["width"], 130);
    assert_eq!(
        mode_pending["windows"][0]["pending"],
        json!({"mode":"fullscreen","size":{"width":800,"height":600}})
    );
    client.commit(&mut server, &window.surface, (800, 600));
    let maximized = snapshot(&server, &policy, &reload);
    assert_eq!(maximized["windows"][0]["mode"], "maximized");
    assert_eq!(maximized["windows"][0]["pending"]["mode"], "fullscreen");
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    let fullscreen = snapshot(&server, &policy, &reload);
    assert_eq!(fullscreen["windows"][0]["mode"], "fullscreen");
    assert!(fullscreen["windows"][0]["pending"].is_null());
}
