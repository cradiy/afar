use super::*;
mod axis;
mod dial;
mod key;
use axis::{Ring, RingLog, Strip, StripLog};
use dial::{Dial, DialLog};
pub(super) use pad::ZwpTabletPadV2 as Pad;
use smithay::wayland::tablet_manager::{
    TabletPadControl, TabletPadDescriptor, TabletPadGroupDescriptor,
};
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_pad_group_v2::{self as group, ZwpTabletPadGroupV2 as Group},
    zwp_tablet_pad_v2::{self as pad},
};

#[derive(Default)]
pub(super) struct Events {
    events: Vec<pad::Event>,
    order: Arc<Mutex<Vec<&'static str>>>,
}
pub(super) type Log = Arc<Mutex<Events>>;
#[derive(Default)]
struct GroupEvents {
    events: Vec<group::Event>,
    order: Option<Arc<Mutex<Vec<&'static str>>>>,
}
type GroupLog = Arc<Mutex<GroupEvents>>;

impl Dispatch<Pad, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &Pad,
        event: pad::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match &event {
            pad::Event::Group { pad_group } => {
                pad_group.data::<GroupLog>().unwrap().lock().unwrap().order =
                    Some(log.order.clone());
            }
            pad::Event::Enter { .. } => log.order.lock().unwrap().push("enter"),
            pad::Event::Leave { .. } => log.order.lock().unwrap().push("leave"),
            pad::Event::Button { .. } => log.order.lock().unwrap().push("button"),
            pad::Event::Removed => log.order.lock().unwrap().push("removed"),
            _ => (),
        }
        log.events.push(event);
    }
    event_created_child!(Probe, Pad, [0 => (Group, GroupLog::default())]);
}
impl Dispatch<Group, GroupLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Group,
        event: group::Event,
        log: &GroupLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match &event {
            group::Event::ModeSwitch { .. } => {
                log.order.as_ref().unwrap().lock().unwrap().push("mode")
            }
            group::Event::Ring { ring } => {
                ring.data::<RingLog>().unwrap().lock().unwrap().order = log.order.clone()
            }
            group::Event::Dial { dial } => {
                dial.data::<DialLog>().unwrap().lock().unwrap().order = log.order.clone()
            }
            group::Event::Strip { strip } => {
                strip.data::<StripLog>().unwrap().lock().unwrap().order = log.order.clone()
            }
            _ => (),
        }
        log.events.push(event);
    }
    event_created_child!(Probe, Group, [1 => (Ring, RingLog::default()), 2 => (Strip, StripLog::default()), 6 => (Dial, DialLog::default())]);
}

fn identity() -> TabletDescriptor {
    TabletDescriptor {
        name: "Test tablet pad".into(),
        usb_id: None,
        bus_type: None,
        syspath: None,
    }
}
fn setup() -> WaylandServer {
    let mut server = super::setup();
    server
        .state
        .add_pad(
            identity(),
            TabletPadDescriptor {
                buttons: 4,
                rings: 2,
                strips: 2,
                dials: 2,
                groups: vec![
                    TabletPadGroupDescriptor {
                        buttons: vec![0, 1],
                        rings: vec![0],
                        strips: vec![1],
                        dials: vec![1],
                        modes: 2,
                    },
                    TabletPadGroupDescriptor {
                        buttons: vec![2],
                        rings: vec![1],
                        strips: vec![0],
                        dials: vec![0],
                        modes: 1,
                    },
                ],
            },
            Some(tablet()),
        )
        .unwrap();
    server
}
fn bind(client: &mut TestClient, server: &mut WaylandServer) -> (Global, Pad, Vec<Group>) {
    bind_version(client, server, 1)
}
fn bind_version(
    client: &mut TestClient,
    server: &mut WaylandServer,
    version: u32,
) -> (Global, Pad, Vec<Group>) {
    let global = super::bind_version(client, server, version);
    let pad = global.lock().unwrap().pads[0].clone();
    let groups = pad
        .data::<Log>()
        .unwrap()
        .lock()
        .unwrap()
        .events
        .iter()
        .filter_map(|event| {
            if let pad::Event::Group { pad_group } = event {
                Some(pad_group.clone())
            } else {
                None
            }
        })
        .collect();
    (global, pad, groups)
}
fn events(pad: &Pad) -> Vec<pad::Event> {
    std::mem::take(&mut pad.data::<Log>().unwrap().lock().unwrap().events)
}
fn order(pad: &Pad) -> Vec<&'static str> {
    std::mem::take(
        &mut *pad
            .data::<Log>()
            .unwrap()
            .lock()
            .unwrap()
            .order
            .lock()
            .unwrap(),
    )
}
fn mode_serial(group: &Group) -> u32 {
    group
        .data::<GroupLog>()
        .unwrap()
        .lock()
        .unwrap()
        .events
        .iter()
        .rev()
        .find_map(|event| {
            if let group::Event::ModeSwitch { serial, .. } = event {
                Some(*serial)
            } else {
                None
            }
        })
        .unwrap()
}
fn button(server: &mut WaylandServer, index: u32, pressed: bool, mode: u32) {
    server.state.pad_button(
        &identity(),
        index,
        if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        },
        usize::from(index == 2),
        mode,
        InputTime::now(),
    );
}
fn focus(server: &mut WaylandServer, client: &TestClient, native: &Native) {
    assert!(server.set_keyboard_focus(Some(&native.id(server, client))));
}

#[test]
fn pad_metadata_and_mode_events_precede_buttons_without_moving_mouse_focus() {
    let mut server = setup();
    let (mut client, native, _image) = window(&mut server, 0);
    let (_global, pad, groups) = bind(&mut client, &mut server);
    let metadata = events(&pad);
    assert!(
        metadata
            .iter()
            .any(|event| matches!(event, pad::Event::Buttons { buttons: 4 }))
    );
    assert!(matches!(metadata.last(), Some(pad::Event::Done)));
    for (group, expected) in groups.iter().zip([vec![0, 1], vec![2]]) {
        let log = group.data::<GroupLog>().unwrap().lock().unwrap();
        let buttons = log
            .events
            .iter()
            .find_map(|event| {
                if let group::Event::Buttons { buttons } = event {
                    Some(buttons)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            buttons
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(matches!(log.events.last(), Some(group::Event::Done)));
    }
    server.pointer_motion((35., 4.).into(), InputTime::now());
    let mouse_focus = server.state.pointer.current_focus();
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    assert_eq!(order(&pad), ["enter", "mode", "mode"]);
    assert!(events(&pad).iter().any(
        |event| matches!(event, pad::Event::Enter { surface, .. } if surface == &native.surface)
    ));
    button(&mut server, 0, true, 1);
    client.sync(&mut server);
    assert_eq!(order(&pad), ["mode", "button"]);
    button(&mut server, 0, false, 1);
    client.sync(&mut server);
    assert_eq!(order(&pad), ["button"]);
    events(&pad);
    button(&mut server, 3, true, 0);
    button(&mut server, 3, false, 0);
    client.sync(&mut server);
    assert_eq!(order(&pad), ["mode"]);
    assert!(
        events(&pad).is_empty(),
        "reserved mode toggle must not act as an application button"
    );
    assert_eq!(server.state.pointer.current_focus(), mouse_focus);
    assert_eq!(server.cursor_position(), Some((35., 4.).into()));
}

#[test]
fn held_pad_buttons_keep_their_owner_until_release_and_then_follow_keyboard_focus() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (_, pa, _) = bind(&mut a, &mut server);
    let (_, pb, _) = bind(&mut b, &mut server);
    focus(&mut server, &a, &na);
    a.sync(&mut server);
    b.sync(&mut server);
    order(&pa);
    order(&pb);
    events(&pa);
    events(&pb);
    button(&mut server, 0, true, 0);
    focus(&mut server, &b, &nb);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(order(&pa), ["button"]);
    assert!(order(&pb).is_empty());
    button(&mut server, 0, false, 0);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(order(&pa), ["button", "leave"]);
    assert_eq!(order(&pb), ["enter", "mode", "mode"]);
    assert!(
        !events(&pb)
            .iter()
            .any(|event| matches!(event, pad::Event::Button { .. }))
    );
    button(&mut server, 2, true, 0);
    b.sync(&mut server);
    assert_eq!(order(&pb), ["button"]);
}

#[test]
fn pad_target_loss_cancels_buttons_before_leave_and_does_not_replay_them() {
    for cause in ["unmap", "pause", "lock", "output", "remove", "tablet"] {
        let mut server = setup();
        let (mut client, native, image) = window(&mut server, 0);
        let (_, pad, _) = bind(&mut client, &mut server);
        focus(&mut server, &client, &native);
        button(&mut server, 0, true, 0);
        client.sync(&mut server);
        order(&pad);
        events(&pad);
        let mut locker = None;
        match cause {
            "unmap" => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
            }
            "pause" => server.set_input_active(false),
            "lock" => {
                server.enable_session_lock();
                locker = Some(session_lock::Locker::new(&mut server));
            }
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
            }
            "remove" => server.state.remove_pad(&identity()),
            "tablet" => server.state.remove_tablet(&tablet()),
            _ => unreachable!(),
        }
        client.sync(&mut server);
        let expected = if matches!(cause, "remove" | "tablet") {
            vec!["button", "leave", "removed"]
        } else {
            vec!["button", "leave"]
        };
        assert_eq!(order(&pad), expected, "{cause}");
        assert!(events(&pad).iter().any(|event| matches!(event, pad::Event::Button { button: 0, state, .. } if *state == wayland_client::WEnum::Value(pad::ButtonState::Released))), "{cause}");
        if matches!(cause, "remove" | "tablet") {
            continue;
        }
        if cause == "pause" {
            server.set_input_active(true);
        }
        if cause == "unmap" {
            native.map(&mut client, &mut server, &image);
            server.place_window(&native.id(&server, &client), (0, 0).into());
            focus(&mut server, &client, &native);
        }
        button(&mut server, 0, false, 0);
        client.sync(&mut server);
        assert!(
            !events(&pad)
                .iter()
                .any(|event| matches!(event, pad::Event::Button { .. })),
            "{cause}: orphaned release"
        );
        drop(locker);
    }
}

#[test]
fn pad_feedback_requires_the_current_binding_mode_serial_and_focus() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (_, pa, ga) = bind(&mut a, &mut server);
    let (_, pb, gb) = bind(&mut b, &mut server);
    focus(&mut server, &a, &na);
    a.sync(&mut server);
    let serial = mode_serial(&ga[0]);
    pa.set_feedback(0, "Draw".into(), serial);
    pa.set_feedback(0, "Stale".into(), serial.wrapping_add(100));
    pa.set_feedback(3, "Reserved".into(), serial);
    pb.set_feedback(0, "Foreign".into(), serial);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Button(0), "Draw".into())]
    );
    // A second binding must receive current modes without invalidating the first.
    let (_, late, lg) = bind(&mut a, &mut server);
    pa.set_feedback(0, "Still valid".into(), serial);
    late.set_feedback(0, "Late".into(), mode_serial(&lg[0]));
    a.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [
            (
                identity(),
                TabletPadControl::Button(0),
                "Still valid".into()
            ),
            (identity(), TabletPadControl::Button(0), "Late".into())
        ]
    );
    button(&mut server, 3, true, 1);
    a.sync(&mut server);
    pa.set_feedback(0, "Old mode".into(), serial);
    pa.set_feedback(0, "New mode".into(), mode_serial(&ga[0]));
    a.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Button(0), "New mode".into())]
    );
    focus(&mut server, &b, &nb);
    a.sync(&mut server);
    b.sync(&mut server);
    pa.set_feedback(0, "Old focus".into(), mode_serial(&ga[0]));
    pb.set_feedback(0, "New focus".into(), mode_serial(&gb[0]));
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(identity(), TabletPadControl::Button(0), "New focus".into())]
    );
}

#[test]
fn destroyed_tablet_binding_cannot_receive_pad_events_without_a_new_enter() {
    let mut server = setup();
    let (mut client, native, _image) = window(&mut server, 0);
    let (global, pad, _) = bind(&mut client, &mut server);
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    global.lock().unwrap().tablets[0].destroy();
    client.sync(&mut server);
    server.set_keyboard_focus(None);
    client.sync(&mut server);
    order(&pad);
    events(&pad);
    focus(&mut server, &client, &native);
    button(&mut server, 0, true, 1);
    button(&mut server, 0, false, 1);
    client.sync(&mut server);
    assert!(
        order(&pad).is_empty(),
        "no mode or button may precede enter"
    );
    assert!(events(&pad).is_empty());
    let (_, replacement, groups) = bind(&mut client, &mut server);
    assert_eq!(order(&replacement), ["enter", "mode", "mode"]);
    assert!(
        groups[0]
            .data::<GroupLog>()
            .unwrap()
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|event| matches!(event, group::Event::ModeSwitch { mode: 1, .. }))
    );
    button(&mut server, 0, true, 1);
    client.sync(&mut server);
    assert!(order(&pad).is_empty());
    assert_eq!(order(&replacement), ["button"]);
}

#[test]
fn pad_groups_survive_parent_destruction_and_devices_can_be_republished() {
    let mut server = setup();
    let (mut client, native, _image) = window(&mut server, 0);
    let (global, pad, groups) = bind(&mut client, &mut server);
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    let serial = mode_serial(&groups[0]);
    global.lock().unwrap().seat.as_ref().unwrap().destroy();
    global.lock().unwrap().manager.as_ref().unwrap().destroy();
    client.sync(&mut server);
    pad.set_feedback(0, "After seat destroy".into(), serial);
    client.sync(&mut server);
    assert_eq!(
        server.state.take_pad_feedback(),
        [(
            identity(),
            TabletPadControl::Button(0),
            "After seat destroy".into()
        )]
    );
    pad.destroy();
    client.sync(&mut server);
    order(&pad);
    button(&mut server, 3, true, 1);
    client.sync(&mut server);
    assert_eq!(order(&pad), ["mode"]);
    assert_ne!(mode_serial(&groups[0]), serial);
    for group in groups {
        group.destroy();
    }
    client.sync(&mut server);
    server.state.remove_pad(&identity());
    server
        .state
        .add_pad(
            identity(),
            TabletPadDescriptor {
                buttons: 1,
                rings: 0,
                strips: 0,
                dials: 0,
                groups: vec![TabletPadGroupDescriptor {
                    buttons: vec![0],
                    rings: vec![],
                    strips: vec![],
                    dials: vec![],
                    modes: 1,
                }],
            },
            Some(tablet()),
        )
        .unwrap();
    let (_, replacement, _) = bind(&mut client, &mut server);
    server.state.refresh_pads();
    client.sync(&mut server);
    assert!(
        events(&replacement)
            .iter()
            .any(|event| matches!(event, pad::Event::Enter { .. }))
    );
}
