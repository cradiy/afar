use super::{
    switching::{Keys, tap},
    *,
};
use smithay::input::keyboard::XkbConfig;

fn configured(layout: &str, variant: &str, options: &str) -> (WaylandServer, FloatingPolicy) {
    let mut server = WaylandServer::with_keyboard(XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout,
        variant,
        options: Some(options.into()),
    })
    .unwrap();
    let policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    (server, policy)
}

#[test]
fn non_latin_groups_keep_window_navigation_and_keyboard_modes_without_remapping_text() {
    let (mut server, mut policy) = configured("us,ru", "", "grp:alt_shift_toggle");
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (100, 80));
    let right = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&left.id, (20, 20).into());
    server.place_window(&right.id, (300, 20).into());
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42]);
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
    chord(&mut server, &mut policy, &[56, 35]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&right.id));
    chord(&mut server, &mut policy, &[56, 65]);
    tap(&mut server, &mut policy, 38);
    chord(&mut server, &mut policy, &[42, 38]);
    tap(&mut server, &mut policy, 28);
    assert_eq!(
        server.window(&right.id).unwrap().location(),
        Some((380, 20).into())
    );
    assert!(!server.window_interacting());
    client.sync(&mut server);
    assert!(
        !keys
            .lock()
            .unwrap()
            .iter()
            .any(|(code, _)| [35, 38, 65, 28].contains(code))
    );
    tap(&mut server, &mut policy, 35);
    client.sync(&mut server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 35)
            .count(),
        2
    );
    let _inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &right.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 35]);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&right.id));
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 35)
            .count(),
        4
    );
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
}

#[test]
fn latin_layouts_and_alternate_levels_follow_their_configured_symbols() {
    // Dvorak puts H on the physical J key. Global bindings follow its symbols,
    // rather than substituting a hardcoded US physical position.
    let (mut server, mut policy) = configured("us", "dvorak", "");
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (100, 80));
    let right = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&left.id, (20, 20).into());
    server.place_window(&right.id, (300, 20).into());
    chord(&mut server, &mut policy, &[56, 36]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    let (mut server, mut policy) = configured("us", "altgr-intl", "");
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    // AltGr+J produces a non-ASCII symbol on this Latin group. It must not be
    // reinterpreted as the base-level J navigation binding while Alt is held.
    chord(&mut server, &mut policy, &[56, 100, 36]);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 36)
            .count(),
        2
    );
}
