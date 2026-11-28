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
fn switcher_includes_and_restores_minimized_windows_while_excluding_unbuffered_surfaces() {
    let (mut server, mut policy) = server();
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    // Create an unmapped/bufferless toplevel role that must never appear in the switcher.
    let ghost_surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let ghost_xdg = client.probe.shell.as_ref().unwrap().get_xdg_surface(
        &ghost_surface,
        &client.queue.handle(),
        (),
    );
    let _ghost_top = ghost_xdg.get_toplevel(&client.queue.handle(), ());
    ghost_surface.commit();
    client.sync(&mut server);

    policy.reconcile_windows(&mut server, true);
    server.set_window_minimized(&b.id, true);
    focus(&mut server, &mut policy, &origin);
    assert!(server.window(&b.id).unwrap().is_minimized());

    // Minimized window `b` appears in Switcher while bufferless `ghost` is excluded:
    // cycling wraps across exactly [origin, b] and confirming `b` restores and focuses it.
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.is_active());
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    // While held, `b` remains minimized until selection is confirmed.
    assert!(server.window(&b.id).unwrap().is_minimized());
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &origin.id);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert!(!server.window(&b.id).unwrap().is_minimized());
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    // When only one real window `b` remains alongside bufferless `ghost`,
    // Alt+Tab opens the switcher for `b` while still excluding `ghost`.
    origin.top.destroy();
    origin._xdg.destroy();
    origin.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.is_active());
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert!(!policy.switching.is_active());
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    // Even if the single remaining real window `b` is minimized, Alt+Tab can still surface and restore it.
    server.set_window_minimized(&b.id, true);
    assert!(server.keyboard_focus().is_none());
    chord(&mut server, &mut policy, &[56, 15]);
    assert!(!server.window(&b.id).unwrap().is_minimized());
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

#[test]
fn single_focused_window_opens_switcher_in_either_direction_and_survives_closing_other_windows() {
    let (mut server, mut policy) = server();
    // Empty space still does not open the switcher.
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(!policy.switching.is_active());
    key(&mut server, &mut policy, 56, KeyState::Released);

    let mut client = Client::new(&mut server);
    let only = client.window(&mut server, (120, 90));
    policy.reconcile_windows(&mut server, true);
    focus(&mut server, &mut policy, &only);

    // Works in both forward and reverse directions, with wrap=false and wrap=true, and cancels cleanly on Escape.
    for wrap in [false, true] {
        if policy.settings.borrow().switcher.wrap != wrap {
            let mut updated = policy.settings.borrow().clone();
            updated.switcher.wrap = wrap;
            assert!(policy.offer_configuration(&mut server, updated).unwrap());
        }

        for reverse in [false, true] {
            key(&mut server, &mut policy, 56, KeyState::Pressed);
            if reverse {
                key(&mut server, &mut policy, 42, KeyState::Pressed);
            }
            tap(&mut server, &mut policy, 15);
            assert!(policy.switching.is_active());
            assert_eq!(policy.switching.selected().unwrap().id(), &only.id);
            tap(&mut server, &mut policy, 1);
            assert!(!policy.switching.is_active());
            assert_eq!(server.keyboard_focus(), Some(&only.id));
            if reverse {
                key(&mut server, &mut policy, 42, KeyState::Released);
            }
            key(&mut server, &mut policy, 56, KeyState::Released);
        }
    }

    // Closing an unselected second window while switching keeps the remaining focused window in the switcher.
    let background = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    focus(&mut server, &mut policy, &background);
    focus(&mut server, &mut policy, &only);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &background.id);
    // Step back onto `only` so closing `background` drops an unselected candidate.
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &only.id);
    background.top.destroy();
    background._xdg.destroy();
    background.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(policy.switching.is_active());
    assert_eq!(policy.switching.selected().unwrap().id(), &only.id);
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert!(!policy.switching.is_active());
    assert_eq!(server.keyboard_focus(), Some(&only.id));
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
    let other = client.window(&mut server, (100, 80));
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
    focus(&mut server, &mut policy, &other);
    focus(&mut server, &mut policy, &origin);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &other.id);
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
fn held_modifier_hl_navigation_respects_wrap_setting_and_is_read_only() {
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

    // 1. Default `switcher { wrap #true }`: recent order is [d, c, b, a].
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &c.id);

    // 'l' steps right and wraps past the end; 'h' steps left and wraps back.
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &d.id);
    tap(&mut server, &mut policy, 35);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);

    // Switcher is strictly read-only: 'd', 'x', and Delete do not close or mutate windows.
    for code in [32, 45, 111] {
        tap(&mut server, &mut policy, code);
    }
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 0);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);

    key(&mut server, &mut policy, 56, KeyState::Released);
    assert!(!policy.switching.is_active());
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // 2. Reload `switcher { wrap #false }`: recent order is now [a, d, c, b].
    let mut no_wrap = interaction_settings();
    no_wrap.switcher.wrap = false;
    assert!(policy.offer_configuration(&mut server, no_wrap).unwrap());

    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &d.id);
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &c.id);
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);
    // Clamps at the right boundary instead of wrapping back to `a`.
    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &b.id);

    // Step all the way left and verify clamping at index 0 (`a`).
    tap(&mut server, &mut policy, 35);
    tap(&mut server, &mut policy, 35);
    tap(&mut server, &mut policy, 35);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);
    tap(&mut server, &mut policy, 35);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);

    tap(&mut server, &mut policy, 38);
    assert_eq!(policy.switching.selected().unwrap().id(), &d.id);
    key(&mut server, &mut policy, 56, KeyState::Released);
    assert_eq!(server.keyboard_focus(), Some(&d.id));
}

#[test]
fn switcher_opens_on_focused_window_or_cursor_output_in_multi_output_setup() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let first = server.output_identity().unwrap();
    server.publish_output(
        afar_core::wayland::OutputDescription {
            name: "DP-1".into(),
            ..afar_core::wayland::OutputDescription::nested()
        },
        afar_core::wayland::OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (800, 600).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
            location: (800, 0).into(),
        },
    );
    let dp1 = server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade();
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (200, 150));
    assert!(server.select_output(&dp1));
    let b = client.window(&mut server, (200, 150));
    assert!(server.select_output(&first));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&b.id).unwrap().output_identity(), Some(dp1.clone()));

    // Focused window on secondary output places the Switcher on DP-1 even while `first` is selected.
    focus(&mut server, &mut policy, &b);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.is_active());
    assert_eq!(
        policy
            .switching
            .output()
            .and_then(|head| head.upgrade())
            .map(|head| head.name())
            .as_deref(),
        Some("DP-1")
    );
    tap(&mut server, &mut policy, 1);
    key(&mut server, &mut policy, 56, KeyState::Released);

    // With no focused window (all minimized), cursor on DP-1 still places Switcher on DP-1.
    server.set_window_minimized(&a.id, true);
    server.set_window_minimized(&b.id, true);
    policy.reconcile_windows(&mut server, true);
    assert!(server.keyboard_focus().is_none());
    server.pointer_motion((900., 300.).into(), InputTime::now());
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert!(policy.switching.is_active());
    assert_eq!(
        policy
            .switching
            .output()
            .and_then(|head| head.upgrade())
            .map(|head| head.name())
            .as_deref(),
        Some("DP-1")
    );
    tap(&mut server, &mut policy, 1);
    key(&mut server, &mut policy, 56, KeyState::Released);
}
