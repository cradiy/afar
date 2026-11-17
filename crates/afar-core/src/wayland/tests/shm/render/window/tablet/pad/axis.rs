use super::*;
pub(super) use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_pad_ring_v2::{self as ring, ZwpTabletPadRingV2 as Ring},
    zwp_tablet_pad_strip_v2::{self as strip, ZwpTabletPadStripV2 as Strip},
};

type Order = Arc<Mutex<Vec<&'static str>>>;
pub(super) struct AxisEvents<E> {
    pub events: Vec<E>,
    pub order: Option<Order>,
}
impl<E> Default for AxisEvents<E> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            order: None,
        }
    }
}
pub(super) type RingLog = Arc<Mutex<AxisEvents<ring::Event>>>;
pub(super) type StripLog = Arc<Mutex<AxisEvents<strip::Event>>>;
impl Dispatch<Ring, RingLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Ring,
        event: ring::Event,
        log: &RingLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        let name = match event {
            ring::Event::Source { .. } => "ring-source",
            ring::Event::Angle { .. } => "angle",
            ring::Event::Stop => "ring-stop",
            ring::Event::Frame { .. } => "ring-frame",
            _ => unreachable!(),
        };
        log.order.as_ref().unwrap().lock().unwrap().push(name);
        log.events.push(event);
    }
}
impl Dispatch<Strip, StripLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Strip,
        event: strip::Event,
        log: &StripLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        let name = match event {
            strip::Event::Source { .. } => "strip-source",
            strip::Event::Position { .. } => "position",
            strip::Event::Stop => "strip-stop",
            strip::Event::Frame { .. } => "strip-frame",
            _ => unreachable!(),
        };
        log.order.as_ref().unwrap().lock().unwrap().push(name);
        log.events.push(event);
    }
}
fn axes(groups: &[Group]) -> ([Ring; 2], [Strip; 2]) {
    let mut rings = Vec::new();
    let mut strips = Vec::new();
    for group in groups {
        for event in &group.data::<GroupLog>().unwrap().lock().unwrap().events {
            match event {
                group::Event::Ring { ring } => rings.push(ring.clone()),
                group::Event::Strip { strip } => strips.push(strip.clone()),
                _ => (),
            }
        }
    }
    // The device's strip indices deliberately differ from group announcement order.
    strips.reverse();
    (rings.try_into().unwrap(), strips.try_into().unwrap())
}
fn ring_events(ring: &Ring) -> Vec<ring::Event> {
    std::mem::take(&mut ring.data::<RingLog>().unwrap().lock().unwrap().events)
}
fn strip_events(strip: &Strip) -> Vec<strip::Event> {
    std::mem::take(&mut strip.data::<StripLog>().unwrap().lock().unwrap().events)
}
fn frame(
    server: &mut WaylandServer,
    control: TabletPadControl,
    position: Option<f64>,
    finger: bool,
    mode: u32,
) {
    let group = match control {
        TabletPadControl::Ring(0) | TabletPadControl::Strip(1) => 0,
        _ => 1,
    };
    server.state.pad_axis(
        &identity(),
        control,
        position,
        (group, mode),
        finger,
        InputTime::from_micros(123_456_000),
    );
}

#[test]
fn pad_axes_preserve_group_membership_source_position_stop_and_frame_order() {
    let mut server = setup();
    let (mut client, native, _image) = window(&mut server, 0);
    let (_, pad, groups) = bind(&mut client, &mut server);
    let (rings, strips) = axes(&groups);
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    order(&pad);
    frame(
        &mut server,
        TabletPadControl::Ring(0),
        Some(359.25),
        true,
        1,
    );
    frame(&mut server, TabletPadControl::Strip(0), Some(0.5), true, 0);
    client.sync(&mut server);
    assert_eq!(
        order(&pad),
        [
            "mode",
            "ring-source",
            "angle",
            "ring-frame",
            "strip-source",
            "position",
            "strip-frame"
        ]
    );
    let ring_frame = ring_events(&rings[0]);
    assert!(
        matches!(ring_frame.as_slice(), [ring::Event::Source { source }, ring::Event::Angle { degrees }, ring::Event::Frame { time: 123456 }] if *source == wayland_client::WEnum::Value(ring::Source::Finger) && *degrees == 359.25)
    );
    assert!(
        matches!(strip_events(&strips[0]).as_slice(), [strip::Event::Source { source }, strip::Event::Position { position: 32768 }, strip::Event::Frame { time: 123456 }] if *source == wayland_client::WEnum::Value(strip::Source::Finger))
    );
    assert!(ring_events(&rings[1]).is_empty());
    assert!(strip_events(&strips[1]).is_empty());
    frame(&mut server, TabletPadControl::Ring(0), None, true, 1);
    frame(&mut server, TabletPadControl::Strip(0), None, true, 0);
    client.sync(&mut server);
    assert_eq!(
        order(&pad),
        [
            "ring-source",
            "ring-stop",
            "ring-frame",
            "strip-source",
            "strip-stop",
            "strip-frame"
        ]
    );
    // Unknown sources have no source event and must not pin focus indefinitely.
    frame(&mut server, TabletPadControl::Ring(1), Some(45.0), false, 0);
    for position in [0.0, 1.0] {
        frame(
            &mut server,
            TabletPadControl::Strip(1),
            Some(position),
            false,
            1,
        );
    }
    client.sync(&mut server);
    assert!(matches!(
        ring_events(&rings[1]).as_slice(),
        [
            ring::Event::Angle { degrees: 45.0 },
            ring::Event::Frame { .. }
        ]
    ));
    assert!(matches!(
        strip_events(&strips[1]).as_slice(),
        [
            strip::Event::Position { position: 0 },
            strip::Event::Frame { .. },
            strip::Event::Position { position: 65535 },
            strip::Event::Frame { .. }
        ]
    ));
    server.set_keyboard_focus(None);
    client.sync(&mut server);
    assert!(matches!(
        events(&pad).last(),
        Some(pad::Event::Leave { .. })
    ));
}

#[test]
fn pad_axis_gestures_finish_on_the_original_owner_and_cancel_before_revoking_focus() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (_, pa, ga) = bind(&mut a, &mut server);
    let (_, pb, gb) = bind(&mut b, &mut server);
    let (ra, sa) = axes(&ga);
    let (rb, sb) = axes(&gb);
    focus(&mut server, &a, &na);
    a.sync(&mut server);
    b.sync(&mut server);
    order(&pa);
    order(&pb);
    frame(&mut server, TabletPadControl::Ring(0), Some(90.0), true, 0);
    frame(&mut server, TabletPadControl::Strip(1), Some(0.3), true, 0);
    focus(&mut server, &b, &nb);
    frame(&mut server, TabletPadControl::Ring(0), None, true, 0);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(
        events(&pb)
            .iter()
            .all(|event| !matches!(event, pad::Event::Enter { .. }))
    );
    frame(&mut server, TabletPadControl::Strip(1), None, true, 0);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(matches!(
        order(&pa).as_slice(),
        [
            "ring-source",
            "angle",
            "ring-frame",
            "strip-source",
            "position",
            "strip-frame",
            "ring-source",
            "ring-stop",
            "ring-frame",
            "strip-source",
            "strip-stop",
            "strip-frame",
            "leave"
        ]
    ));
    assert_eq!(order(&pb), ["enter", "mode", "mode"]);
    assert!(ring_events(&rb[0]).is_empty());
    assert!(strip_events(&sb[1]).is_empty());
    ring_events(&ra[0]);
    strip_events(&sa[1]);
    for cause in ["pause", "unmap", "lock", "output", "remove"] {
        let mut server = setup();
        let (mut client, native, image) = window(&mut server, 0);
        let (_, pad, groups) = bind(&mut client, &mut server);
        let (rings, strips) = axes(&groups);
        focus(&mut server, &client, &native);
        frame(&mut server, TabletPadControl::Ring(0), Some(12.0), true, 0);
        frame(&mut server, TabletPadControl::Strip(1), Some(0.25), true, 0);
        client.sync(&mut server);
        order(&pad);
        ring_events(&rings[0]);
        strip_events(&strips[1]);
        let mut locker = None;
        match cause {
            "pause" => server.set_input_active(false),
            "unmap" => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
            }
            "lock" => {
                server.enable_session_lock();
                locker = Some(session_lock::Locker::new(&mut server));
            }
            "remove" => server.state.remove_pad(&identity()),
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
            }
            _ => unreachable!(),
        }
        client.sync(&mut server);
        let mut expected = vec![
            "ring-source",
            "ring-stop",
            "ring-frame",
            "strip-source",
            "strip-stop",
            "strip-frame",
            "leave",
        ];
        if cause == "remove" {
            expected.push("removed");
        }
        assert_eq!(order(&pad), expected, "{cause}");
        ring_events(&rings[0]);
        strip_events(&strips[1]);
        if cause == "remove" {
            continue;
        }
        if cause == "pause" {
            server.set_input_active(true);
            focus(&mut server, &client, &native);
        }
        if cause == "unmap" {
            native.map(&mut client, &mut server, &image);
            server.place_window(&native.id(&server, &client), (0, 0).into());
            focus(&mut server, &client, &native);
        }
        frame(&mut server, TabletPadControl::Ring(0), Some(50.0), true, 0);
        frame(&mut server, TabletPadControl::Strip(1), Some(0.6), true, 0);
        frame(&mut server, TabletPadControl::Ring(0), None, true, 0);
        frame(&mut server, TabletPadControl::Strip(1), None, true, 0);
        client.sync(&mut server);
        assert!(
            ring_events(&rings[0]).is_empty(),
            "{cause}: old gesture leaked"
        );
        assert!(
            strip_events(&strips[1]).is_empty(),
            "{cause}: old gesture leaked"
        );
        if matches!(cause, "pause" | "unmap") {
            frame(&mut server, TabletPadControl::Ring(0), Some(75.0), true, 0);
            frame(&mut server, TabletPadControl::Strip(1), Some(0.75), true, 0);
            client.sync(&mut server);
            assert!(
                matches!(
                    ring_events(&rings[0]).as_slice(),
                    [
                        ring::Event::Source { .. },
                        ring::Event::Angle { degrees: 75.0 },
                        ring::Event::Frame { .. }
                    ]
                ),
                "{cause}: new gesture remained suppressed"
            );
            assert!(
                matches!(
                    strip_events(&strips[1]).as_slice(),
                    [
                        strip::Event::Source { .. },
                        strip::Event::Position { position: 49151 },
                        strip::Event::Frame { .. }
                    ]
                ),
                "{cause}: new gesture remained suppressed"
            );
        }
        drop(locker);
    }
}

#[test]
fn axis_feedback_uses_its_own_group_serial_and_axes_survive_parent_destruction() {
    let mut server = setup();
    let (mut client, native, _image) = window(&mut server, 0);
    let (global, pad, groups) = bind(&mut client, &mut server);
    let (rings, strips) = axes(&groups);
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    let serial = mode_serial(&groups[0]);
    rings[0].set_feedback("Ring action".into(), serial);
    strips[1].set_feedback("Strip action".into(), serial);
    strips[0].set_feedback("Wrong group".into(), serial);
    client.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [
            (identity(), TabletPadControl::Ring(0), "Ring action".into()),
            (
                identity(),
                TabletPadControl::Strip(1),
                "Strip action".into()
            )
        ]
    );
    frame(&mut server, TabletPadControl::Ring(0), Some(15.0), false, 1);
    client.sync(&mut server);
    rings[0].set_feedback("Old mode".into(), serial);
    strips[1].set_feedback("Current mode".into(), mode_serial(&groups[0]));
    client.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(
            identity(),
            TabletPadControl::Strip(1),
            "Current mode".into()
        )]
    );
    let current = mode_serial(&groups[0]);
    global.lock().unwrap().seat.as_ref().unwrap().destroy();
    pad.destroy();
    for group in &groups {
        group.destroy();
    }
    client.sync(&mut server);
    ring_events(&rings[0]);
    rings[0].set_feedback("Surviving ring".into(), current);
    frame(&mut server, TabletPadControl::Ring(0), Some(30.0), true, 1);
    frame(&mut server, TabletPadControl::Ring(0), None, true, 1);
    client.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(
            identity(),
            TabletPadControl::Ring(0),
            "Surviving ring".into()
        )]
    );
    assert!(matches!(
        ring_events(&rings[0]).as_slice(),
        [
            ring::Event::Source { .. },
            ring::Event::Angle { degrees: 30.0 },
            ring::Event::Frame { .. },
            ring::Event::Source { .. },
            ring::Event::Stop,
            ring::Event::Frame { .. }
        ]
    ));
    // Destroying one child does not suppress its surviving siblings.
    rings[0].destroy();
    client.sync(&mut server);
    frame(&mut server, TabletPadControl::Ring(0), Some(60.0), false, 1);
    frame(&mut server, TabletPadControl::Strip(1), Some(1.0), false, 1);
    client.sync(&mut server);
    assert!(matches!(
        strip_events(&strips[1]).as_slice(),
        [
            strip::Event::Position { position: 65535 },
            strip::Event::Frame { .. }
        ]
    ));
    server.state.remove_pad(&identity());
    strips[1].set_feedback("Removed device".into(), current);
    client.sync(&mut server);
    assert!(server.state.take_pad_feedback().is_empty());
}
