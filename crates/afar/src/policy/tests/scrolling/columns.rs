use super::*;
use crate::policy::tests::switching::Keys;
use wayland_client::protocol::wl_keyboard;

fn invoke(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    window: &Native,
    action: &str,
    direction: &str,
) -> Result<OperationOutcome, afar_control::Failure> {
    let handle = format!(
        "w{}",
        server.window(&window.id).unwrap().mapping_order().unwrap()
    );
    let invocation = afar_control::Invocation::parse(
        afar_control::json!({
            "action": action, "target": handle, "args": {"direction": direction}
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    policy.execute_window_control(server, invocation)
}

fn toggle_full_width(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    window: &Native,
) -> Result<OperationOutcome, afar_control::Failure> {
    policy.execute_window_control(
        server,
        afar_control::Invocation {
            action: afar_control::Action::LayoutToggleFullWidth {},
            target: Some(format!(
                "w{}",
                server.window(&window.id).unwrap().mapping_order().unwrap()
            )),
        },
    )
}

#[test]
fn initially_full_width_columns_shrink_on_the_first_toggle_and_keep_grouped_heights() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (320, 200));
    let b = client.window(&mut server, (400, 300));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    for width in [488, 984, 488] {
        chord(&mut server, &mut policy, &[125, 33]);
        assert_eq!(slot(&server, &b).size.w, width);
        assert_eq!(slot(&server, &a).size.w, 984);
    }
    // Reversals before a client commits must keep the narrower restore width.
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size.w, 488);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    let heights = [slot(&server, &a).size.h, slot(&server, &b).size.h];
    for width in [488, 984, 488] {
        toggle_full_width(&mut policy, &mut server, &b).unwrap();
        settle(&mut client, &mut server, &[&a, &b]);
        assert_eq!(slot(&server, &a).size.w, width);
        assert_eq!(slot(&server, &b).size.w, width);
        assert_eq!(
            [slot(&server, &a).size.h, slot(&server, &b).size.h],
            heights
        );
        assert_eq!(server.keyboard_focus(), Some(&b.id));
        assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Normal);
    }
}

#[test]
fn super_f_and_ipc_toggle_column_width_without_changing_client_modes_or_neighbor_widths() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    policy
        .request_window(
            &mut server,
            &b.id,
            afar_core::wayland::WindowOperation::Resize((80, 0).into()),
        )
        .unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    let original = slot(&server, &b).size;
    assert_eq!(original.w, 576);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((0, 0).into(), (1000, 600).into())
    );
    let states = &client.probe.toplevel_states[&b.top.id().protocol_id()];
    assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Normal);
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(slot(&server, &b).loc.x, 504);
    assert_eq!(slot(&server, &a).size.w, 496);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size, original);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    // Repeated toggles need not wait for a client buffer to preserve the saved width.
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size, original);
}

#[test]
fn full_width_keeps_grouped_row_heights_and_rejects_a_constrained_member_atomically() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    policy
        .request_window(
            &mut server,
            &b.id,
            afar_core::wayland::WindowOperation::Resize((0, 40).into()),
        )
        .unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    a.top.set_max_size(700, 0);
    a.surface.commit();
    client.sync(&mut server);
    let original = [slot(&server, &a), slot(&server, &b)];
    let count = client.probe.sizes.len();
    assert_eq!(
        toggle_full_width(&mut policy, &mut server, &b)
            .unwrap_err()
            .code,
        "constraint_conflict"
    );
    client.sync(&mut server);
    assert_eq!([slot(&server, &a), slot(&server, &b)], original);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "a rejected width toggle sent partial configures"
    );
    a.top.set_max_size(0, 0);
    a.surface.commit();
    client.sync(&mut server);
    toggle_full_width(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    for (window, old) in [&a, &b].into_iter().zip(original) {
        let geometry = slot(&server, window);
        assert_eq!(geometry.size.w, 1000);
        assert_eq!(geometry.size.h, old.size.h);
        assert_eq!(geometry.loc.y, old.loc.y);
        let states = &client.probe.toplevel_states[&window.top.id().protocol_id()];
        assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
        assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    }
    chord(&mut server, &mut policy, &[125, 37]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!([slot(&server, &a), slot(&server, &b)], original);
}

#[test]
fn full_width_tracks_output_changes_and_vertical_resize_keeps_the_saved_column_width() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    toggle_full_width(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    output(&mut server, (1200, 700), 1.);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 1200);
    policy
        .request_window(
            &mut server,
            &a.id,
            afar_core::wayland::WindowOperation::Resize((0, -100).into()),
        )
        .unwrap();
    settle(&mut client, &mut server, &[&a]);
    toggle_full_width(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 596);
    toggle_full_width(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    policy
        .request_window(
            &mut server,
            &a.id,
            afar_core::wayland::WindowOperation::Resize((-50, 0).into()),
        )
        .unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 1150);
    toggle_full_width(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 1200);
    toggle_full_width(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 1150);
}

#[test]
fn grouped_rows_accept_modified_navigation_and_reordering_while_plain_j_k_reach_the_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let restore = server.window(&c.id).unwrap().floating_geometry();
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[125, 26]);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((504, 0).into(), (496, 296).into())
    );
    assert_eq!(
        slot(&server, &c),
        Rectangle::new((504, 304).into(), (496, 296).into())
    );
    chord(&mut server, &mut policy, &[125, 37]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    chord(&mut server, &mut policy, &[125, 42, 36]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(slot(&server, &b).loc.y, 304);
    assert_eq!(slot(&server, &c).loc.y, 0);
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[125, 38]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&b.id),
        "returning to a column must remember its focused row"
    );
    client.sync(&mut server);
    assert!(
        !keys
            .lock()
            .unwrap()
            .iter()
            .any(|(key, _)| matches!(key, 36 | 37)),
        "modified layout keys leaked to the client"
    );
    for key in [36, 37] {
        chord(&mut server, &mut policy, &[key]);
    }
    client.sync(&mut server);
    let delivered: Vec<_> = keys
        .lock()
        .unwrap()
        .iter()
        .filter(|(key, _)| matches!(key, 36 | 37))
        .copied()
        .collect();
    assert_eq!(
        delivered,
        [
            (36, wl_keyboard::KeyState::Pressed),
            (36, wl_keyboard::KeyState::Released),
            (37, wl_keyboard::KeyState::Pressed),
            (37, wl_keyboard::KeyState::Released)
        ]
    );
    chord(&mut server, &mut policy, &[125, 29, 27]);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert!(slot(&server, &c).loc.x < slot(&server, &b).loc.x);
    assert_eq!(slot(&server, &b).size, (496, 600).into());
    assert_eq!(slot(&server, &c).size, (496, 600).into());
    assert_eq!(server.window(&c.id).unwrap().floating_geometry(), restore);
}

#[test]
fn constrained_join_is_atomic_and_ipc_moves_rows_and_columns_with_the_same_semantics() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    for window in [&a, &b] {
        window.top.set_min_size(1, 400);
        window.surface.commit();
    }
    client.sync(&mut server);
    let before = [slot(&server, &a), slot(&server, &b)];
    let count = client.probe.sizes.len();
    assert_eq!(
        invoke(&mut policy, &mut server, &b, "layout.join", "left")
            .unwrap_err()
            .code,
        "constraint_conflict"
    );
    client.sync(&mut server);
    assert_eq!([slot(&server, &a), slot(&server, &b)], before);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "a rejected join sent partial configures"
    );
    for window in [&a, &b] {
        window.top.set_min_size(1, 100);
        window.surface.commit();
    }
    client.sync(&mut server);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    invoke(&mut policy, &mut server, &b, "layout.move", "up").unwrap();
    assert_eq!(slot(&server, &b).loc.y, 0);
    assert_eq!(slot(&server, &a).loc.y, 304);
    invoke(&mut policy, &mut server, &b, "layout.split", "left").unwrap();
    assert!(slot(&server, &b).loc.x < slot(&server, &a).loc.x);
    assert_eq!(
        invoke(&mut policy, &mut server, &b, "layout.split", "right").unwrap(),
        OperationOutcome::Unchanged
    );
    invoke(&mut policy, &mut server, &b, "layout.move", "right").unwrap();
    assert!(slot(&server, &a).loc.x < slot(&server, &b).loc.x);
}

#[test]
fn fullscreen_and_maximized_rows_get_temporary_columns_and_return_to_their_original_row() {
    for maximize in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut client = Client::new(&mut server);
        let a = client.window(&mut server, (100, 80));
        let b = client.window(&mut server, (100, 80));
        a.top.set_min_size(600, 1);
        a.surface.commit();
        client.sync(&mut server);
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&a, &b]);
        invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
        settle(&mut client, &mut server, &[&a, &b]);
        let old = [slot(&server, &a), slot(&server, &b)];
        chord(
            &mut server,
            &mut policy,
            if maximize { &[125, 50] } else { &[125, 42, 33] },
        );
        client.sync(&mut server);
        client.commit(&mut server, &b.surface, (1000, 600));
        policy.reconcile_windows(&mut server, true);
        assert_ne!(slot(&server, &a).loc.x, slot(&server, &b).loc.x);
        assert_eq!(slot(&server, &a).size.h, 600);
        assert_eq!(
            invoke(&mut policy, &mut server, &b, "layout.join", "left")
                .unwrap_err()
                .code,
            "unsupported_operation"
        );
        invoke(&mut policy, &mut server, &b, "layout.move", "left").unwrap();
        assert!(slot(&server, &b).loc.x < slot(&server, &a).loc.x);
        chord(
            &mut server,
            &mut policy,
            if maximize { &[125, 50] } else { &[125, 42, 33] },
        );
        client.sync(&mut server);
        assert_eq!(
            server.window_pending(&b.id).unwrap().size,
            Some(old[1].size)
        );
        client.commit(&mut server, &b.surface, (old[1].size.w, old[1].size.h));
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&a, &b]);
        assert_eq!([slot(&server, &a), slot(&server, &b)], old);
        assert_eq!(server.keyboard_focus(), Some(&b.id));
        assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Normal);
    }
}

#[test]
fn minimization_floating_unmapping_and_new_constraints_reflow_only_the_affected_column() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    invoke(&mut policy, &mut server, &c, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let unaffected = slot(&server, &a);
    server.set_window_minimized(&c.id, true);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b).size.h, 600);
    assert_eq!(slot(&server, &a), unaffected);
    server.set_window_minimized(&c.id, false);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    policy
        .request_floating(&mut server, &c.id, Some(true))
        .unwrap();
    assert_eq!(slot(&server, &b).size.h, 600);
    c.top.set_fullscreen(None);
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&c.id).unwrap().tiled_geometry().is_none());
    c.top.unset_fullscreen();
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    policy
        .request_floating(&mut server, &c.id, Some(false))
        .unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &c).size.h, 296);
    c.top.set_min_size(1, 500);
    c.surface.commit();
    b.top.set_min_size(1, 500);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_ne!(
        slot(&server, &b).loc.x,
        slot(&server, &c).loc.x,
        "new committed limits must not leave overlapping rows"
    );
    c.surface.attach(None, 0, 0);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b).size.h, 600);
}

#[test]
fn grouped_resize_shares_width_adjusts_adjacent_heights_and_escape_restores_every_member() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    invoke(&mut policy, &mut server, &c, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    policy
        .request_window(
            &mut server,
            &b.id,
            afar_core::wayland::WindowOperation::Resize((80, 40).into()),
        )
        .unwrap();
    assert_eq!(slot(&server, &b).size, (576, 336).into());
    assert_eq!(slot(&server, &c).size, (576, 256).into());
    assert_eq!(slot(&server, &a).size.w, 496);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let before = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    chord(&mut server, &mut policy, &[125, 29, 19]);
    chord(&mut server, &mut policy, &[106]);
    chord(&mut server, &mut policy, &[108]);
    assert_eq!(slot(&server, &c).size, (592, 272).into());
    assert_eq!(slot(&server, &b).size, (592, 320).into());
    chord(&mut server, &mut policy, &[1]);
    policy.recover_windows(&mut server);
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        before
    );
    server.set_window_minimized(&c.id, true);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &b).size.h,
        600,
        "a remaining row must reclaim the column height after its neighbor is hidden"
    );
    server.set_window_minimized(&c.id, false);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b).size, before[1].size);
    assert_eq!(slot(&server, &c).size, before[2].size);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    let geometry = slot(&server, &c);
    let start = (
        f64::from(geometry.loc.x) + 400.,
        f64::from(geometry.loc.y) + 10.,
    );
    server.pointer_motion(start.into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_motion((start.0 + 24., start.1 - 20.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &b).size, (600, 316).into());
    assert_eq!(slot(&server, &c).size, (600, 276).into());
    assert_eq!(
        slot(&server, &c).loc.y,
        324,
        "top-edge resize must preserve the column's opposite edge"
    );
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
}

#[test]
fn disconnecting_the_original_column_does_not_attach_a_restored_fullscreen_window_to_a_new_column()
{
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut original_client = Client::new(&mut server);
    let a = original_client.window(&mut server, (100, 80));
    let mut client = Client::new(&mut server);
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    original_client.sync(&mut server);
    client.sync(&mut server);
    original_client.commit(&mut server, &a.surface, (496, 600));
    client.commit(&mut server, &b.surface, (496, 600));
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    original_client.sync(&mut server);
    original_client.commit(&mut server, &a.surface, (496, 296));
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 296));
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    drop(original_client);
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&a.id).is_none());
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (496, 600));
    server.activate_window(&b.id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 296));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&b, &c]);
    assert_ne!(slot(&server, &b).loc.x, slot(&server, &c).loc.x);
    assert_eq!(slot(&server, &b).size.h, 600);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

#[test]
fn all_fullscreen_members_restore_one_column_in_the_original_row_order() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    invoke(&mut policy, &mut server, &c, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let before = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    for window in [&a, &b, &c] {
        window.top.set_fullscreen(None);
    }
    client.sync(&mut server);
    for window in [&a, &b, &c] {
        client.commit(&mut server, &window.surface, (1000, 600));
    }
    policy.reconcile_windows(&mut server, true);
    assert!(slot(&server, &a).loc.x < slot(&server, &b).loc.x);
    assert!(slot(&server, &b).loc.x < slot(&server, &c).loc.x);
    for window in [&a, &b, &c] {
        window.top.unset_fullscreen();
    }
    client.sync(&mut server);
    for (window, geometry) in [&a, &b, &c].into_iter().zip(before) {
        client.commit(
            &mut server,
            &window.surface,
            (geometry.size.w, geometry.size.h),
        );
    }
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        before
    );
}

#[test]
fn a_fullscreen_return_keeps_relative_row_order_after_the_preceding_window_closes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    invoke(&mut policy, &mut server, &c, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    b.top.set_fullscreen(None);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    a.top.destroy();
    a._xdg.destroy();
    a.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    b.top.unset_fullscreen();
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 195));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&b, &c]);
    assert_eq!(slot(&server, &b).loc.x, slot(&server, &c).loc.x);
    assert!(slot(&server, &b).loc.y < slot(&server, &c).loc.y);
}

#[test]
fn same_app_tabs_switch_by_keyboard_and_pointer_and_runtime_overrides_the_rule() {
    let mut server = WaylandServer::new().unwrap();
    let settings = unpadded_settings();
    let mut policy = DesktopPolicy::new(&mut server, settings.clone()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    for window in [&a, &b] {
        window.top.set_app_id("org.example.Editor".into());
    }
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    invoke(&mut policy, &mut server, &b, "layout.join", "left").unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    let rows = [slot(&server, &a), slot(&server, &b)];
    assert!(rows[0].loc.y < rows[1].loc.y);

    let mut configured = settings.clone();
    let rules = Settings::parse(
        std::path::Path::new("tabs.kdl"),
        r#"window-rules { rule app-id="org.example.Editor" { tabbed #true; } }"#,
    )
    .unwrap();
    configured.window_rules = rules.window_rules;
    assert!(
        policy
            .offer_configuration(&mut server, configured.clone())
            .unwrap()
    );
    settle(&mut client, &mut server, &[&a, &b]);
    let tab = slot(&server, &a);
    assert_eq!(tab, slot(&server, &b));
    let content = (f64::from(tab.loc.x + 20), f64::from(tab.loc.y + 20)).into();
    assert_eq!(server.window_under(content).unwrap().window, b.id);
    chord(&mut server, &mut policy, &[125, 37]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(server.window_under(content).unwrap().window, a.id);
    chord(&mut server, &mut policy, &[125, 37]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[125, 36]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    chord(&mut server, &mut policy, &[125, 37]);
    server.pointer_motion(
        (
            f64::from(tab.loc.x - afar_core::wayland::WindowTabGroup::WIDTH / 2),
            f64::from(tab.loc.y + tab.size.h / 2 + 16),
        )
            .into(),
        InputTime::now(),
    );
    assert!(policy.pointer_press(&mut server, 0x110, InputTime::now()));
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(server.window_under(content).unwrap().window, b.id);
    assert!(!server.window(&a.id).unwrap().is_minimized());

    chord(&mut server, &mut policy, &[125, 29, 20]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!([slot(&server, &a), slot(&server, &b)], rows);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert!(policy.offer_configuration(&mut server, settings).unwrap());
    assert!(policy.offer_configuration(&mut server, configured).unwrap());
    assert_eq!([slot(&server, &a), slot(&server, &b)], rows);

    let invocation = afar_control::Invocation::parse(
        afar_control::json!({
            "action": "layout.set_tabbed", "target": "focused", "args": {"enabled": true}
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    policy
        .execute_window_control(&mut server, invocation)
        .unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &a), slot(&server, &b));
    assert!(server.set_window_minimized(&b.id, true));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(slot(&server, &a).size, (496, 600).into());
    assert!(server.set_window_minimized(&b.id, false));
    policy.reconcile_windows(&mut server, true);
    chord(&mut server, &mut policy, &[125, 36]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size, (496, 600).into());
    b.top.set_app_id("org.example.Editor".into());
    b.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &a), slot(&server, &b));
}

#[test]
fn tab_toggle_collects_an_app_restores_its_columns_and_remembers_singletons() {
    let mut server = WaylandServer::new().unwrap();
    let mut settings = unpadded_settings();
    settings.layout.column_width = 0.25;
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1600, 720), 1.);
    let mut client = Client::new(&mut server);
    let editor = |top: &xdg_toplevel::XdgToplevel| top.set_app_id("org.example.Editor".into());
    let a = client.window_with(&mut server, (140, 100), editor);
    let other = client.window_with(&mut server, (140, 100), |top| {
        top.set_app_id("org.example.Other".into())
    });
    let b = client.window_with(&mut server, (140, 100), editor);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &other, &b]);
    let originals = [&a, &other, &b].map(|window| slot(&server, window));
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    chord(&mut server, &mut policy, &[125, 29, 20]);
    settle(&mut client, &mut server, &[&a, &other, &b]);
    assert_eq!(slot(&server, &a), slot(&server, &b));
    assert_ne!(slot(&server, &a).loc.x, slot(&server, &other).loc.x);
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    let late = client.window(&mut server, (140, 100));
    policy.reconcile_windows(&mut server, true);
    assert_ne!(slot(&server, &late).loc.x, slot(&server, &b).loc.x);
    editor(&late.top);
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &other, &b, &late]);
    assert_eq!(slot(&server, &late), slot(&server, &b));
    chord(&mut server, &mut policy, &[125, 29, 20]);
    settle(&mut client, &mut server, &[&a, &other, &b, &late]);
    let restored = [&a, &other, &b].map(|window| slot(&server, window));
    let pan = restored[0].loc.x - originals[0].loc.x;
    for (old, current) in originals.into_iter().zip(restored) {
        assert_eq!(
            current,
            Rectangle::new((old.loc.x + pan, old.loc.y).into(), old.size)
        );
    }
    assert_ne!(slot(&server, &late).loc.x, slot(&server, &b).loc.x);
    assert_eq!(server.keyboard_focus(), Some(&late.id));

    for window in [&b, &late] {
        window.top.destroy();
        window._xdg.destroy();
        window.surface.destroy();
    }
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    commands::execute(&mut server, Command::Focus(a.id.clone()));
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[125, 29, 20]);
    let fresh = client.window_with(&mut server, (140, 100), editor);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &other, &fresh]);
    assert_eq!(slot(&server, &a), slot(&server, &fresh));
}

#[test]
fn tab_toggle_supports_mixed_app_stacked_columns() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window_with(&mut server, (140, 100), |top| {
        top.set_app_id("org.example.Alpha".into())
    });
    let b = client.window_with(&mut server, (140, 100), |top| {
        top.set_app_id("org.example.Beta".into())
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);

    // Join `b` into `a`'s column via Super+[, then toggle tabbed via Ctrl+Super+T.
    chord(&mut server, &mut policy, &[125, 26]);
    settle(&mut client, &mut server, &[&a, &b]);
    let stacked = [slot(&server, &a), slot(&server, &b)];
    assert_ne!(stacked[0], stacked[1]);

    chord(&mut server, &mut policy, &[29, 125, 20]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &a), slot(&server, &b));
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    chord(&mut server, &mut policy, &[125, 37]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // Toggling off restores the stacked column geometry.
    chord(&mut server, &mut policy, &[29, 125, 20]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!([slot(&server, &a), slot(&server, &b)], stacked);
}
