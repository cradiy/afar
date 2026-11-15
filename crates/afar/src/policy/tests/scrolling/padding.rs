use super::*;

#[test]
fn default_padding_survives_full_width_and_focus_changes_while_client_modes_ignore_it() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, half_width_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &a),
        Rectangle::new((8, 8).into(), (488, 584).into())
    );
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((8, 8).into(), (984, 584).into())
    );
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(slot(&server, &a).loc, (8, 8).into());
    assert_eq!(slot(&server, &b).loc, (504, 8).into());
    chord(&mut server, &mut policy, &[125, 38]);
    assert_eq!(slot(&server, &b).loc, (8, 8).into());
    for keys in [&[125, 50][..], &[125, 42, 33][..]] {
        chord(&mut server, &mut policy, keys);
        client.sync(&mut server);
        client.commit(&mut server, &b.surface, (1000, 600));
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            server.window(&b.id).unwrap().location(),
            Some((0, 0).into())
        );
        chord(&mut server, &mut policy, keys);
        client.sync(&mut server);
        client.commit(&mut server, &b.surface, (984, 584));
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            slot(&server, &b),
            Rectangle::new((8, 8).into(), (984, 584).into())
        );
    }
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size, (488, 584).into());
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

#[test]
fn padding_reload_updates_a_full_width_group_and_its_resize_edges_without_losing_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, half_width_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 26]);
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    let next = Settings::parse(
        std::path::Path::new("padding.kdl"),
        "layout { scrolling { column-width 0.5; }; padding { top 12; right 20; bottom 24; left 28; } }",
    )
    .unwrap();
    assert!(policy.offer_configuration(&mut server, next).unwrap());
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &a),
        Rectangle::new((28, 12).into(), (952, 278).into())
    );
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((28, 298).into(), (952, 278).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    let start = (500., 310.);
    server.pointer_motion(start.into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    server.pointer_motion((500., 290.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &a).size.h, 258);
    assert_eq!(slot(&server, &b).loc.y, 278);
    assert_eq!(slot(&server, &b).size.h, 298);
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size.w, 472);
    assert_eq!(slot(&server, &b).size.h, 298);
}

#[test]
fn output_shrink_with_no_padded_area_keeps_windows_reachable() {
    for kind in [
        crate::config::LayoutKind::Scrolling,
        crate::config::LayoutKind::MasterStack,
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut settings = Settings::defaults();
        settings.layout.selected = kind;
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut client = Client::new(&mut server);
        let a = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&a]);
        let configured = client.probe.sizes.len();
        output(&mut server, (16, 16), 1.);
        policy.reconcile_windows(&mut server, true);
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (100, 80));
        policy.recover_windows(&mut server);
        assert!(server.window(&a.id).unwrap().is_constraint_floating());
        assert_eq!(
            server.window(&a.id).unwrap().location(),
            Some((0, 0).into())
        );
        assert_eq!(server.keyboard_focus(), Some(&a.id));
        assert!(
            client.probe.sizes[configured..]
                .iter()
                .all(|(width, height)| *width > 0 && *height > 0)
        );
        output(&mut server, (1000, 600), 1.);
        policy.reconcile_windows(&mut server, true);
        if kind == crate::config::LayoutKind::Scrolling {
            settle(&mut client, &mut server, &[&a]);
            assert_eq!(slot(&server, &a).loc, (8, 8).into());
        }
    }
}
