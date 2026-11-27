use std::sync::Mutex;
use wayland_client::protocol::wl_keyboard;

use super::*;

pub(super) type Keys = Arc<Mutex<Vec<(u32, wl_keyboard::KeyState)>>>;
impl Dispatch<wl_keyboard::WlKeyboard, Keys> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        keys: &Keys,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key, state, serial, ..
        } = event
        {
            if state == wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed) {
                probe.key_serial = Some(serial);
            }
            keys.lock()
                .unwrap()
                .push((key, state.into_result().unwrap()));
        }
    }
}

pub(super) fn key(
    server: &mut WaylandServer,
    policy: &mut DesktopPolicy,
    code: u32,
    state: KeyState,
) {
    server.keyboard_key(Keycode::new(code + 8), state, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
}
pub(super) fn tap(server: &mut WaylandServer, policy: &mut DesktopPolicy, code: u32) {
    key(server, policy, code, KeyState::Pressed);
    key(server, policy, code, KeyState::Released);
}
fn focus(server: &mut WaylandServer, policy: &mut DesktopPolicy, window: &Native) {
    commands::execute(server, Command::Focus(window.id.clone()));
    policy.dispatch_shortcuts(server).unwrap();
}
fn server() -> (WaylandServer, DesktopPolicy) {
    let mut server = WaylandServer::new().unwrap();
    let policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    (server, policy)
}

#[test]
fn alt_tab_freezes_recent_order_while_held_and_commits_only_the_final_choice() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for window in [&a, &b, &c] {
        focus(&mut server, &mut policy, window);
    }
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    tap(&mut server, &mut policy, 15);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);
    key(&mut server, &mut policy, 42, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    key(&mut server, &mut policy, 42, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Released);
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&c.id),
        "preview focus polluted recent-use order"
    );
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

#[test]
fn preview_keeps_minimized_windows_hidden_until_confirmation() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for window in [&b, &c] {
        server.set_window_minimized(&window.id, true);
    }
    focus(&mut server, &mut policy, &origin);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    let first = policy.switching.selected().unwrap().id().clone();
    assert_ne!(first, origin.id);
    tap(&mut server, &mut policy, 15);
    let second = policy.switching.selected().unwrap().id().clone();
    assert_ne!(first, second);
    assert_ne!(second, origin.id);
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    assert!(
        [&b, &c]
            .iter()
            .all(|window| server.window(&window.id).unwrap().is_minimized())
    );
    tap(&mut server, &mut policy, 1);
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    for window in [&b, &c] {
        assert!(server.window(&window.id).unwrap().is_minimized());
    }
    key(&mut server, &mut policy, 56, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    tap(&mut server, &mut policy, 15);
    let selected = policy.switching.selected().unwrap().id().clone();
    key(&mut server, &mut policy, 56, KeyState::Released);
    for window in [&b, &c] {
        assert_eq!(
            server.window(&window.id).unwrap().is_minimized(),
            window.id != selected
        );
    }
    for window in [&origin, &b, &c] {
        server.set_window_minimized(&window.id, true);
    }
    policy.reconcile_windows(&mut server, true);
    assert!(server.keyboard_focus().is_none());
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.selected().is_some());
    assert!(server.keyboard_focus().is_none());
    tap(&mut server, &mut policy, 1);
    assert!(server.keyboard_focus().is_none());
    for window in [&origin, &b, &c] {
        assert!(server.window(&window.id).unwrap().is_minimized());
    }
    key(&mut server, &mut policy, 56, KeyState::Released);
}

#[test]
fn inhibition_applies_to_start_but_cannot_split_an_owned_switch_or_leak_binding_edges() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    focus(&mut server, &mut policy, &a);
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    let inhibit = |client: &Client, window: &Native| {
        client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
            &window.surface,
            client.probe.seat.as_ref().unwrap(),
            &client.queue.handle(),
            (),
        )
    };
    let origin_inhibitor = inhibit(&client, &a);
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 15]);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(key, _)| *key == 15)
            .count(),
        2
    );
    origin_inhibitor.destroy();
    let _selected_inhibitor = inhibit(&client, &b);
    client.sync(&mut server);
    keys.lock().unwrap().clear();
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert!(!server.keyboard_shortcuts_inhibited());
    tap(&mut server, &mut policy, 1);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    key(&mut server, &mut policy, 56, KeyState::Released);
    client.sync(&mut server);
    assert!(
        !keys
            .lock()
            .unwrap()
            .iter()
            .any(|(key, _)| *key == 15 || *key == 1)
    );
    tap(&mut server, &mut policy, 15);
    client.sync(&mut server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(key, _)| *key == 15)
            .count(),
        2
    );
}

#[test]
fn losing_the_selected_window_retires_the_switch_without_targeting_a_replacement_role() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    focus(&mut server, &mut policy, &origin);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &other.id);
    other.top.destroy();
    other._xdg.destroy();
    other.surface.destroy();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    let replacement = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(!policy.switching.is_active());
    assert_eq!(server.keyboard_focus(), Some(&replacement.id));
    tap(&mut server, &mut policy, 1);
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert_eq!(server.keyboard_focus(), Some(&replacement.id));
}

#[test]
fn modal_parent_minimization_and_paused_seats_preserve_the_original_visibility_requests() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (100, 80));
    let parent = client.window(&mut server, (100, 80));
    let dialog = client.window(&mut server, (100, 80));
    dialog.top.set_parent(Some(&parent.top));
    let hint = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &dialog.top,
        &client.queue.handle(),
        (),
    );
    hint.set_modal();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    server.set_window_minimized(&parent.id, true);
    focus(&mut server, &mut policy, &origin);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.selected().is_some());
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    tap(&mut server, &mut policy, 1);
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    assert!(
        server
            .window(&parent.id)
            .unwrap()
            .is_minimized_independently()
    );
    assert!(
        !server
            .window(&dialog.id)
            .unwrap()
            .is_minimized_independently()
    );
    key(&mut server, &mut policy, 56, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.selected().is_some());
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    server.set_input_active(false);
    policy.reconcile_windows(&mut server, false);
    assert!(server.keyboard_focus().is_none());
    server.set_input_active(true);
    policy.reconcile_windows(&mut server, true);
    assert!(
        server
            .window(&parent.id)
            .unwrap()
            .is_minimized_independently()
    );
    assert!(
        !server
            .window(&dialog.id)
            .unwrap()
            .is_minimized_independently()
    );
    assert_eq!(server.keyboard_focus(), Some(&origin.id));
    server.set_window_minimized(&parent.id, false);
    assert!(!server.window(&dialog.id).unwrap().is_minimized());
}

#[test]
fn batched_handoff_keys_drain_before_modifier_release_commits_the_switch() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for window in [&a, &b, &c] {
        focus(&mut server, &mut policy, window);
    }
    for (code, state) in [
        (56, KeyState::Pressed),
        (15, KeyState::Pressed),
        (15, KeyState::Released),
        (15, KeyState::Pressed),
        (15, KeyState::Released),
        (56, KeyState::Released),
    ] {
        server.keyboard_key(Keycode::new(code + 8), state, InputTime::now());
    }
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
}

#[test]
fn held_modifier_hl_navigation_and_in_place_close_preserve_switcher_continuity() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (120, 90));
    let b = client.window(&mut server, (120, 90));
    let c = client.window(&mut server, (120, 90));
    let d = client.window(&mut server, (120, 90));
    policy.reconcile_windows(&mut server, true);
    for window in [&a, &b, &c, &d] {
        focus(&mut server, &mut policy, window);
    }

    // Recent order is [d, c, b, a]; Alt+Tab selects c (index 1).
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &c.id);

    // Pressing 'l' (evdev 38) steps right to b; 'h' (evdev 35) steps left back to c.
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);
    tap(&mut server, &mut policy, 35);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);

    // Pressing 'd' (evdev 32) requests closing 'b'; when 'b' unmaps, switcher stays
    // active and selects the surviving neighbor ('a') rather than aborting.
    tap(&mut server, &mut policy, 32);
    b.top.destroy();
    b._xdg.destroy();
    b.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(policy.switching.is_active());
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);

    // Releasing Alt commits 'a'.
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert!(!policy.switching.is_active());
    assert_eq!(server.keyboard_focus(), Some(&a.id));
}
