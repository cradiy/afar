use super::*;

mod centering;
mod columns;
mod dropping;
mod edge_scroll;
mod floating;
mod insertion;
mod outputs;
mod padding;
mod widths;

fn half_width_settings() -> Settings {
    let mut settings = Settings::defaults();
    settings.layout.column_width = 0.5;
    settings
}

fn unpadded_settings() -> Settings {
    let mut settings = half_width_settings();
    settings.layout.padding = crate::config::Padding::default();
    settings
}

fn slot(server: &WaylandServer, window: &Native) -> Rectangle<i32, Logical> {
    server.window(&window.id).unwrap().tiled_geometry().unwrap()
}

fn settle(client: &mut Client, server: &mut WaylandServer, windows: &[&Native]) {
    client.sync(server);
    for window in windows {
        let size = slot(server, window).size;
        client.commit(server, &window.surface, (size.w, size.h));
    }
}

#[test]
fn super_shift_f_enters_real_fullscreen_and_restores_the_original_half_width_tile() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let original = slot(&server, &c);
    let floating = server.window(&c.id).unwrap().floating_geometry();
    for fullscreen in [true, false] {
        chord(&mut server, &mut policy, &[125, 42, 33]);
        client.sync(&mut server);
        let states = &client.probe.toplevel_states[&c.top.id().protocol_id()];
        assert_eq!(
            states.contains(&(xdg_toplevel::State::Fullscreen as u32)),
            fullscreen
        );
        assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
        client.commit(
            &mut server,
            &c.surface,
            if fullscreen { (1000, 600) } else { (496, 600) },
        );
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            server.window(&c.id).unwrap().mode(),
            if fullscreen {
                WindowMode::Fullscreen
            } else {
                WindowMode::Normal
            }
        );
        assert_eq!(
            server.window(&c.id).unwrap().location(),
            Some(if fullscreen {
                (0, 0).into()
            } else {
                original.loc
            })
        );
        assert_eq!(slot(&server, &a).size.w, 496);
        assert_eq!(slot(&server, &c).size, original.size);
        if !fullscreen {
            assert_eq!(slot(&server, &c), original);
        }
    }
    // A second keypress before the first fullscreen buffer arrives still restores the tile.
    chord(&mut server, &mut policy, &[125, 42, 33]);
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (1000, 600));
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (496, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&c.id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(slot(&server, &c), original);
    assert_eq!(server.window(&c.id).unwrap().floating_geometry(), floating);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
}

#[test]
fn fullscreen_columns_pan_with_the_strip_when_keyboard_and_automation_change_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    chord(&mut server, &mut policy, &[125, 35]);
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    let x = |server: &WaylandServer, window: &Native| {
        server.window(&window.id).unwrap().location().unwrap().x
    };
    assert_eq!(
        (x(&server, &a), x(&server, &b), x(&server, &c)),
        (-504, 0, 1008)
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[125, 38]);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    assert_eq!(
        (x(&server, &a), x(&server, &b), x(&server, &c)),
        (-1008, -504, 504)
    );
    assert_eq!(
        server.window_under((750., 300.).into()).unwrap().window,
        c.id
    );
    client.sync(&mut server);
    // A client redraw while unfocused must not snap the full column back over its neighbor.
    client.commit(&mut server, &b.surface, (1000, 600));
    assert_eq!(x(&server, &b), -504);
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(x(&server, &b), 0);
    let handle = format!(
        "w{}",
        server.window(&a.id).unwrap().mapping_order().unwrap()
    );
    let invocation = afar_control::Invocation::parse(
        afar_control::json!({"action":"window.focus", "target":handle, "args":{}})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    policy
        .execute_window_control(&mut server, invocation)
        .unwrap();
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(
        (x(&server, &a), x(&server, &b), x(&server, &c)),
        (0, 504, 1512)
    );
    client.sync(&mut server);
    for window in [&a, &b, &c] {
        assert!(
            server.window_pending(&window.id).is_none(),
            "panning must not resize client buffers"
        );
    }
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Fullscreen);
    assert_eq!(slot(&server, &b).size.w, 496);
}

#[test]
fn shift_h_l_reorder_fullscreen_columns_and_normal_neighbors_without_changing_modes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let floating = server.window(&b.id).unwrap().floating_geometry();
    chord(&mut server, &mut policy, &[125, 35]);
    let original = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    chord(&mut server, &mut policy, &[125, 42, 33]);
    chord(&mut server, &mut policy, &[125, 42, 35]);
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        original,
        "an uncommitted mode transition must not reorder columns"
    );
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    chord(&mut server, &mut policy, &[125, 42, 38]);
    assert!(slot(&server, &a).loc.x < slot(&server, &c).loc.x);
    assert!(slot(&server, &c).loc.x < slot(&server, &b).loc.x);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((0, 0).into())
    );
    chord(&mut server, &mut policy, &[125, 42, 35]);
    assert!(slot(&server, &a).loc.x < slot(&server, &b).loc.x);
    assert!(slot(&server, &b).loc.x < slot(&server, &c).loc.x);
    chord(&mut server, &mut policy, &[125, 38]);
    chord(&mut server, &mut policy, &[125, 42, 35]);
    assert!(
        slot(&server, &c).loc.x < slot(&server, &b).loc.x,
        "a normal column must be able to move past its fullscreen neighbor"
    );
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    chord(&mut server, &mut policy, &[125, 42, 38]);
    assert!(slot(&server, &b).loc.x < slot(&server, &c).loc.x);
    client.sync(&mut server);
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Fullscreen);
    assert_eq!(
        server.window(&b.id).unwrap().geometry().unwrap().size,
        (1000, 600).into()
    );
    assert!(server.window_pending(&b.id).is_none());
    assert_eq!(server.window(&b.id).unwrap().floating_geometry(), floating);
}

#[test]
fn configured_half_width_columns_keep_sizes_and_reveal_keyboard_and_ipc_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let mut windows = Vec::new();
    for _ in 0..12 {
        windows.push(client.window(&mut server, (100, 80)));
        policy.reconcile_windows(&mut server, true);
        assert!(
            windows
                .iter()
                .all(|window| slot(&server, window).size == (496, 600).into()),
            "adding columns must never squeeze existing windows"
        );
    }
    assert!(slot(&server, &windows[0]).loc.x < -4000);
    let refs: Vec<_> = windows.iter().collect();
    settle(&mut client, &mut server, &refs);
    let mappings: Vec<_> = server
        .mapped_windows()
        .map(|window| window.mapping().unwrap())
        .collect();
    for index in (0..11).rev() {
        chord(&mut server, &mut policy, &[125, 35]);
        assert_eq!(server.keyboard_focus(), Some(&windows[index].id));
        let geometry = slot(&server, &windows[index]);
        assert!(geometry.loc.x >= 0 && geometry.loc.x + geometry.size.w <= 1000);
        assert_eq!(geometry.size.w, 496);
    }
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(server.keyboard_focus(), Some(&windows[1].id));
    let target = format!(
        "w{}",
        server
            .window(&windows[11].id)
            .unwrap()
            .mapping_order()
            .unwrap()
    );
    let invocation = afar_control::Invocation::parse(
        afar_control::json!({"action":"window.focus", "target":target, "args":{}})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    policy
        .execute_window_control(&mut server, invocation)
        .unwrap();
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &windows[11]).loc.x, 504);
    assert_eq!(
        server
            .mapped_windows()
            .map(|window| window.mapping().unwrap())
            .collect::<Vec<_>>(),
        mappings
    );
    client.sync(&mut server);
    let count = client.probe.sizes.len();
    for _ in 0..3 {
        policy.dispatch_shortcuts(&mut server).unwrap();
    }
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "viewport translation must not send redundant size configures"
    );
    let full_width = Settings::parse(
        std::path::Path::new("scrolling.kdl"),
        "layout { padding { top 0; right 0; bottom 0; left 0; }; scrolling { column-width 1.0; } }",
    )
    .unwrap();
    assert!(policy.offer_configuration(&mut server, full_width).unwrap());
    assert!(
        windows
            .iter()
            .all(|window| slot(&server, window).size.w == 1000)
    );
    assert_eq!(
        server
            .mapped_windows()
            .map(|window| window.mapping().unwrap())
            .collect::<Vec<_>>(),
        mappings
    );
}

#[test]
fn scrolling_drag_resize_and_constraints_change_only_the_chosen_column_and_cancel_cleanly() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    c.top.set_min_size(300, 1);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let floating = server.window(&c.id).unwrap().floating_geometry();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((750., 200.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x110));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    server.pointer_motion((10., 200.).into(), InputTime::now());
    assert!(server.window(&c.id).unwrap().location().unwrap().x < 0);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.reconcile_windows(&mut server, true);
    assert!(slot(&server, &c).loc.x < slot(&server, &b).loc.x);
    chord(&mut server, &mut policy, &[125, 13]);
    assert_eq!(slot(&server, &c).size.w, 512);
    assert_eq!(slot(&server, &b).size.w, 496);
    chord(&mut server, &mut policy, &[125, 29, 19]);
    chord(&mut server, &mut policy, &[106]);
    chord(&mut server, &mut policy, &[106]);
    assert_eq!(
        slot(&server, &c).size.w,
        544,
        "successive steps must resize even while the viewport follows the column"
    );
    chord(&mut server, &mut policy, &[1]);
    policy.recover_windows(&mut server);
    assert_eq!(slot(&server, &c).size.w, 512);
    let geometry = slot(&server, &c);
    server.pointer_motion(
        (f64::from(geometry.loc.x) + 40., 200.).into(),
        InputTime::now(),
    );
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_motion(
        (f64::from(geometry.loc.x) - 500., 200.).into(),
        InputTime::now(),
    );
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &c).size.w, 300);
    assert_eq!(slot(&server, &b).size.w, 496);
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&c.id).unwrap().floating_geometry(), floating);
    output(&mut server, (1200, 900), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &c).size, (300, 900).into());
    assert_eq!(slot(&server, &b).size, (596, 900).into());
}

#[test]
fn scrolling_modes_minimization_floating_switch_and_unmapping_preserve_window_lifetimes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let mapping = server.window(&c.id).unwrap().mapping();
    let floating = server.window(&c.id).unwrap().floating_geometry();
    assert!(server.change_window_mode(
        &c.id,
        afar_core::wayland::WindowModeAction::SetMaximized(true),
    ));
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&c.id).unwrap().location(),
        Some((0, 0).into())
    );
    assert_eq!(slot(&server, &a).size.w, 496);
    c.top.unset_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (496, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &c).loc.x, 504);
    chord(&mut server, &mut policy, &[125, 49]);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&c.id).unwrap().is_minimized());
    chord(&mut server, &mut policy, &[56, 15]);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    assert!(!server.window(&c.id).unwrap().is_minimized());
    chord(&mut server, &mut policy, &[125, 47]);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &c.surface, (100, 80));
    assert!(server.window(&c.id).unwrap().tiled_geometry().is_none());
    assert_eq!(server.window(&c.id).unwrap().floating_geometry(), floating);
    chord(&mut server, &mut policy, &[125, 47]);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &c).loc.x, 504);
    assert_eq!(server.window(&c.id).unwrap().mapping(), mapping);
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    client.sync(&mut server);
    for window in [&a, &b, &c] {
        client.commit(&mut server, &window.surface, (100, 80));
    }
    assert!(
        policy
            .offer_configuration(&mut server, unpadded_settings())
            .unwrap()
    );
    assert_eq!(slot(&server, &c).size.w, 496);
    c.surface.attach(None, 0, 0);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b).size.w, 496);
}

#[test]
fn scrolling_viewport_moves_transient_branches_with_their_column() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    let dialog = client.window(&mut server, (80, 60));
    dialog.top.set_parent(Some(&a.top));
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    let before = server.window(&dialog.id).unwrap().location().unwrap();
    let mut others = Vec::new();
    for _ in 0..4 {
        others.push(client.window(&mut server, (100, 80)));
        policy.reconcile_windows(&mut server, true);
    }
    let shifted = server.window(&dialog.id).unwrap().location().unwrap();
    assert_eq!(shifted.x - before.x, slot(&server, &a).loc.x);
    assert!(server.activate_window(&dialog.id));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &a).loc.x, 0);
    assert_eq!(server.window(&dialog.id).unwrap().location(), Some(before));
}

#[test]
fn client_maximize_requests_are_ignored_in_tiled_layouts_but_allowed_when_floating_or_compositor_driven()
{
    let mut server = WaylandServer::new().unwrap();
    server.defer_initial_configure();
    let mut settings = Settings::defaults();
    settings.layout.column_width = 1.0;
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);

    // Simulate Blender calling xdg_toplevel::set_maximized twice before initial commit.
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg = client
        .probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &client.queue.handle(), ());
    let top = xdg.get_toplevel(&client.queue.handle(), ());
    top.set_app_id("blender".into());
    top.set_maximized();
    top.set_maximized();
    surface.commit();
    client.sync(&mut server);
    assert!(client.probe.sizes.is_empty());

    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    // Default padding is 8 on each side -> 984x584 tiled slot, never Maximized.
    assert_eq!(client.probe.sizes.last(), Some(&(984, 584)));
    let states = &client.probe.toplevel_states[&top.id().protocol_id()];
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert!(states.contains(&(xdg_toplevel::State::TiledLeft as u32)));

    client.commit(&mut server, &surface, (984, 584));
    let id = server.mapped_windows().next().unwrap().id().clone();
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().tiled_geometry(),
        Some(Rectangle::new((8, 8).into(), (984, 584).into()))
    );
    assert!(server.window(&id).unwrap().scrolling_origin().is_some());
    client.sync(&mut server);

    // Post-map client set_maximized must still reply with a non-maximized configure.
    let before_configures = client.probe.sizes.len();
    top.set_maximized();
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.len(), before_configures + 1);
    let states = &client.probe.toplevel_states[&top.id().protocol_id()];
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);

    // Compositor-driven maximization (Super+M / window.set_mode) and client unset_maximized still work.
    assert!(server.change_window_mode(
        &id,
        afar_core::wayland::WindowModeAction::SetMaximized(true),
    ));
    client.sync(&mut server);
    let states = &client.probe.toplevel_states[&top.id().protocol_id()];
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    client.commit(&mut server, &surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    top.unset_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &surface, (984, 584));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);

    // Floating override (Super+V) allows client-initiated maximize requests again.
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    let float_size = *client.probe.sizes.last().unwrap();
    client.commit(&mut server, &surface, float_size);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&id).unwrap().has_floating_override());
    top.set_maximized();
    client.sync(&mut server);
    let states = &client.probe.toplevel_states[&top.id().protocol_id()];
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    client.commit(&mut server, &surface, (1000, 600));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    top.unset_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &surface, float_size);

    // Switching to Floating layout also restores pre-map client set_maximized.
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    let f_surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let f_xdg = client
        .probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&f_surface, &client.queue.handle(), ());
    let f_top = f_xdg.get_toplevel(&client.queue.handle(), ());
    f_top.set_maximized();
    f_surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    let states = &client.probe.toplevel_states[&f_top.id().protocol_id()];
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    client.commit(&mut server, &f_surface, (1000, 600));
    let floating_max_id = server
        .mapped_windows()
        .find(|window| window.id() != &id)
        .unwrap()
        .id()
        .clone();
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&floating_max_id).unwrap().mode(),
        WindowMode::Maximized
    );
}

#[test]
fn initially_fullscreen_window_joins_scrolling_moves_with_viewport_and_restores_cleanly() {
    let mut server = WaylandServer::new().unwrap();
    let mut settings = Settings::defaults();
    settings.layout.column_width = 1.0;
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);

    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);

    // Map a second window directly in Fullscreen before any Normal commit.
    let b = client.window_with(&mut server, (1000, 600), |top| top.set_fullscreen(None));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Fullscreen);
    assert!(
        server.window(&b.id).unwrap().tiled_geometry().is_some(),
        "initially fullscreen window must join scrolling instead of being stranded untiled"
    );
    assert!(server.window(&b.id).unwrap().scrolling_origin().is_some());
    assert_eq!(server.window(&b.id).unwrap().floating_geometry(), None);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((0, 0).into())
    );

    // Directional focus back to column A must scroll B cleanly off-screen to the right.
    chord(&mut server, &mut policy, &[125, 35]); // Super+H (focus left)
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((8, 8).into())
    );
    assert!(
        server.window(&b.id).unwrap().location().unwrap().x >= 1000,
        "initially fullscreen column must scroll off-screen when focusing another column, got {:?}",
        server.window(&b.id).unwrap().location()
    );

    // Refocus B and exit fullscreen -> lands directly in its scrolling tile slot.
    chord(&mut server, &mut policy, &[125, 38]); // Super+L (focus right)
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((0, 0).into())
    );
    b.top.unset_fullscreen();
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(984, 584)));
    let states = &client.probe.toplevel_states[&b.top.id().protocol_id()];
    assert!(states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    client.commit(&mut server, &b.surface, (984, 584));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((8, 8).into())
    );

    // Switching to Floating while an initially fullscreen window is still fullscreen
    // must clear tiled state without inventing a tile-sized floating restore geometry.
    let c = client.window_with(&mut server, (1000, 600), |top| top.set_fullscreen(None));
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&c.id).unwrap().tiled_geometry().is_some());
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    assert!(server.window(&c.id).unwrap().tiled_geometry().is_none());
    assert_eq!(server.window(&c.id).unwrap().floating_geometry(), None);
    c.top.unset_fullscreen();
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(0, 0)));
    client.commit(&mut server, &c.surface, (320, 200));
    assert_eq!(server.window(&c.id).unwrap().mode(), WindowMode::Normal);
}
