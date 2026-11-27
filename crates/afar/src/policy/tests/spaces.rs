use super::*;

#[test]
fn interactive_spaces_switch_preserve_scrolling_layouts_move_windows_and_skip_agent_pool() {
    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("<spaces-test>"),
        "layout { default \"scrolling\"; }",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);

    let space1 = server.active_space();
    let agent = server.create_agent_space("agent/bg-test");

    let a = client.window_with(&mut server, (300, 200), |top| top.set_title("Space1-A".into()));
    let b = client.window_with(&mut server, (300, 200), |top| top.set_title("Space1-B".into()));
    policy.reconcile_windows(&mut server, true);
    commands::execute(&mut server, Command::Focus(a.id.clone()));
    policy.reconcile_windows(&mut server, true);

    let a_pos_before = server.window(&a.id).unwrap().location();
    assert_eq!(server.window(&a.id).unwrap().space(), space1);
    assert_eq!(server.window(&b.id).unwrap().space(), space1);

    // Super+2 (evdev '2' = 3) switches to interactive slot 2.
    chord(&mut server, &mut policy, &[125, 3]);
    let space2 = server.active_space();
    assert_ne!(space2, space1);
    assert_eq!(server.keyboard_focus(), None);

    let c = client.window_with(&mut server, (300, 200), |top| top.set_title("Space2-C".into()));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.window(&c.id).unwrap().space(), space2);
    assert_eq!(server.keyboard_focus(), Some(&c.id));

    // Super+1 (evdev '1' = 2) returns to space 1 and restores a's focus and scrolling placement.
    chord(&mut server, &mut policy, &[125, 2]);
    assert_eq!(server.active_space(), space1);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(server.window(&a.id).unwrap().location(), a_pos_before);

    // Super+Shift+2 moves focused window `a` to space 2 while leaving focus on `b` in space 1.
    chord(&mut server, &mut policy, &[125, 42, 3]);
    assert_eq!(server.active_space(), space1);
    assert_eq!(server.window(&a.id).unwrap().space(), space2);
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    // Super+Page_Down (evdev Page_Down = 109) / Super+Page_Up (104) step only interactive spaces,
    // never landing on the Agent space.
    chord(&mut server, &mut policy, &[125, 109]);
    assert_eq!(server.active_space(), space2);
    assert_ne!(server.active_space(), agent);

    chord(&mut server, &mut policy, &[125, 104]);
    assert_eq!(server.active_space(), space1);
    assert_ne!(server.active_space(), agent);
}
