use super::*;
pub(super) use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_dial_v2::{
    self as dial, ZwpTabletPadDialV2 as Dial,
};
pub(super) type DialLog = Arc<Mutex<axis::AxisEvents<dial::Event>>>;
impl Dispatch<Dial, DialLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Dial,
        event: dial::Event,
        log: &DialLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        log.order
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .push(match event {
                dial::Event::Delta { .. } => "delta",
                dial::Event::Frame { .. } => "dial-frame",
                _ => unreachable!(),
            });
        log.events.push(event);
    }
}
fn dials(groups: &[Group]) -> Vec<Dial> {
    let mut result = Vec::new();
    for group in groups {
        for event in &group.data::<GroupLog>().unwrap().lock().unwrap().events {
            if let group::Event::Dial { dial } = event {
                result.push(dial.clone());
            }
        }
    }
    result.reverse();
    result
}
fn take(dial: &Dial) -> Vec<dial::Event> {
    std::mem::take(&mut dial.data::<DialLog>().unwrap().lock().unwrap().events)
}
fn turn(server: &mut WaylandServer, dial: u32, value: f64, mode: u32) {
    server.state.pad_dial(
        &identity(),
        dial,
        value,
        (usize::from(dial == 0), mode),
        InputTime::from_millis(77),
    );
}

#[test]
fn v2_dials_and_bus_metadata_are_ordered_and_never_sent_to_v1_bindings() {
    let mut server = setup();
    let (mut v1, n1, _i1) = window(&mut server, 0);
    let (mut v2, n2, _i2) = window(&mut server, 40);
    let (g1, p1, groups1) = bind_version(&mut v1, &mut server, 1);
    let (g2, p2, groups2) = bind_version(&mut v2, &mut server, 2);
    assert!(dials(&groups1).is_empty());
    let controls = dials(&groups2);
    assert_eq!(controls.len(), 2);
    let g1 = g1.lock().unwrap();
    let g2 = g2.lock().unwrap();
    let meta1 = g1.tablets[0].data::<TabletLog>().unwrap().lock().unwrap();
    let meta2 = g2.tablets[0].data::<TabletLog>().unwrap().lock().unwrap();
    assert!(
        !meta1
            .iter()
            .any(|event| matches!(event, tablet::Event::Bustype { .. }))
    );
    assert!(
        matches!(&meta2[meta2.len()-2..], [tablet::Event::Bustype { bustype }, tablet::Event::Done] if *bustype == wayland_client::WEnum::Value(tablet::Bustype::Bluetooth))
    );
    drop(meta1);
    drop(meta2);
    drop(g1);
    drop(g2);
    focus(&mut server, &v1, &n1);
    turn(&mut server, 1, 120.0, 0);
    v1.sync(&mut server);
    v2.sync(&mut server);
    assert!(take(&controls[1]).is_empty());
    focus(&mut server, &v2, &n2);
    v1.sync(&mut server);
    v2.sync(&mut server);
    order(&p1);
    order(&p2);
    for _ in 0..3 {
        turn(&mut server, 1, 0.25, 1);
    }
    v2.sync(&mut server);
    assert_eq!(order(&p2), ["mode"]);
    assert!(take(&controls[1]).is_empty(), "no zero delta frame");
    turn(&mut server, 1, 0.25, 1);
    turn(&mut server, 1, 240.0, 1);
    turn(&mut server, 0, -120.0, 0);
    v2.sync(&mut server);
    v1.sync(&mut server);
    assert!(matches!(
        take(&controls[1]).as_slice(),
        [
            dial::Event::Delta { value120: 1 },
            dial::Event::Frame { time: 77 },
            dial::Event::Delta { value120: 240 },
            dial::Event::Frame { time: 77 }
        ]
    ));
    assert!(matches!(
        take(&controls[0]).as_slice(),
        [
            dial::Event::Delta { value120: -120 },
            dial::Event::Frame { time: 77 }
        ]
    ));
    assert_eq!(
        order(&p2),
        [
            "delta",
            "dial-frame",
            "delta",
            "dial-frame",
            "delta",
            "dial-frame"
        ]
    );
    assert!(order(&p1).is_empty());
    server.state.add_tablet(TabletDescriptor {
        bus_type: Some(0x19),
        ..tablet()
    });
    v1.sync(&mut server);
    v2.sync(&mut server);
    let late = super::super::bind_version(&mut v2, &mut server, 2);
    assert!(late.lock().unwrap().tablets.iter().any(|tablet| {
        tablet
            .data::<TabletLog>()
            .unwrap()
            .lock()
            .unwrap()
            .iter()
            .any(|event| {
                matches!(
                    event,
                    tablet::Event::Bustype {
                        bustype: wayland_client::WEnum::Unknown(0x19)
                    }
                )
            })
    }));
}

#[test]
fn dial_fractions_do_not_cross_focus_modes_or_session_boundaries() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (_, _, ga) = bind_version(&mut a, &mut server, 2);
    let (_, _, gb) = bind_version(&mut b, &mut server, 2);
    let da = dials(&ga);
    let db = dials(&gb);
    focus(&mut server, &a, &na);
    turn(&mut server, 1, 0.75, 0);
    focus(&mut server, &b, &nb);
    turn(&mut server, 1, 0.25, 0);
    b.sync(&mut server);
    assert!(take(&db[1]).is_empty());
    turn(&mut server, 1, 0.75, 0);
    b.sync(&mut server);
    assert!(matches!(
        take(&db[1]).as_slice(),
        [
            dial::Event::Delta { value120: 1 },
            dial::Event::Frame { .. }
        ]
    ));
    turn(&mut server, 0, 0.75, 0);
    turn(&mut server, 1, 0.75, 0);
    button(&mut server, 3, true, 1);
    turn(&mut server, 0, 0.25, 0);
    turn(&mut server, 1, 0.25, 1);
    b.sync(&mut server);
    assert!(
        take(&db[1]).is_empty(),
        "mode switch must clear this group's fractions"
    );
    assert!(
        matches!(
            take(&db[0]).as_slice(),
            [
                dial::Event::Delta { value120: 1 },
                dial::Event::Frame { .. }
            ]
        ),
        "other groups retain their own fractions"
    );
    a.sync(&mut server);
    assert!(take(&da[1]).is_empty());
    for cause in ["pause", "unmap", "lock", "output"] {
        let mut server = setup();
        let (mut client, native, image) = window(&mut server, 0);
        let (_, _, groups) = bind_version(&mut client, &mut server, 2);
        let controls = dials(&groups);
        focus(&mut server, &client, &native);
        turn(&mut server, 1, 0.75, 0);
        let mut locker = None;
        match cause {
            "pause" => {
                server.set_input_active(false);
                server.set_input_active(true);
                focus(&mut server, &client, &native);
            }
            "unmap" => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
                native.map(&mut client, &mut server, &image);
                server.place_window(&native.id(&server, &client), (0, 0).into());
                focus(&mut server, &client, &native);
            }
            "lock" => {
                server.enable_session_lock();
                locker = Some(session_lock::Locker::new(&mut server));
            }
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
            }
            _ => unreachable!(),
        }
        turn(&mut server, 1, 0.25, 0);
        client.sync(&mut server);
        assert!(
            take(&controls[1]).is_empty(),
            "{cause}: old fraction leaked"
        );
        if matches!(cause, "pause" | "unmap") {
            turn(&mut server, 1, 0.75, 0);
            client.sync(&mut server);
            assert!(
                matches!(
                    take(&controls[1]).as_slice(),
                    [
                        dial::Event::Delta { value120: 1 },
                        dial::Event::Frame { .. }
                    ]
                ),
                "{cause}: new turns must work"
            );
        }
        drop(locker);
    }
}

#[test]
fn dial_feedback_checks_group_and_owner_and_children_survive_parent_destruction() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (global, pad, ga) = bind_version(&mut a, &mut server, 2);
    let (_, _, gb) = bind_version(&mut b, &mut server, 2);
    let da = dials(&ga);
    let db = dials(&gb);
    focus(&mut server, &a, &na);
    a.sync(&mut server);
    let serial = mode_serial(&ga[0]);
    da[1].set_feedback("Zoom".into(), serial);
    da[0].set_feedback("Wrong group".into(), serial);
    db[1].set_feedback("Foreign".into(), serial);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Dial(1), "Zoom".into())]
    );
    button(&mut server, 3, true, 1);
    a.sync(&mut server);
    da[1].set_feedback("Stale".into(), serial);
    da[1].set_feedback("Current".into(), mode_serial(&ga[0]));
    a.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Dial(1), "Current".into())]
    );
    global.lock().unwrap().seat.as_ref().unwrap().destroy();
    pad.destroy();
    for group in &ga {
        group.destroy();
    }
    a.sync(&mut server);
    turn(&mut server, 1, 120.0, 1);
    a.sync(&mut server);
    assert!(matches!(
        take(&da[1]).as_slice(),
        [
            dial::Event::Delta { value120: 120 },
            dial::Event::Frame { .. }
        ]
    ));
    focus(&mut server, &b, &nb);
    a.sync(&mut server);
    b.sync(&mut server);
    da[1].set_feedback("Old owner".into(), mode_serial(&ga[0]));
    db[1].set_feedback("New owner".into(), mode_serial(&gb[0]));
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Dial(1), "New owner".into())]
    );
    server.state.remove_pad(&identity());
    db[1].set_feedback("Removed".into(), mode_serial(&gb[0]));
    b.sync(&mut server);
    assert!(server.state.take_pad_feedback().is_empty());
}
