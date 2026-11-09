use super::*;

#[test]
fn keyboard_cycling_resolves_modal_parents_without_skipping_or_trapping_focus() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (800, 600), 1.);
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    let mut client = Client::new(&mut server);
    let parent = client.window(&mut server, (100, 80));
    let child = client.window(&mut server, (80, 60));
    let other = client.window(&mut server, (100, 80));
    let last = client.window(&mut server, (100, 80));
    child.top.set_parent(Some(&parent.top));
    let dialog = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &child.top,
        &client.queue.handle(),
        (),
    );
    dialog.set_modal();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&last.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&child.id),
        "cycling past a modal parent skipped its resolved target"
    );
    chord(&mut server, &mut policy, &[56, 42, 64]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&last.id),
        "a parent alias trapped focus in the modal group"
    );
    chord(&mut server, &mut policy, &[56, 64]);
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&other.id));
}
