use super::*;
use wayland_client::protocol::wl_touch;

#[derive(Debug)]
enum Event {
    Down(i32, u32),
    Motion(i32, f64, f64),
    Up(i32),
    Frame,
    Cancel,
}
#[derive(Default)]
pub(super) struct Touch {
    available: bool,
    active: HashMap<i32, u32>,
    events: Vec<Event>,
}
impl Dispatch<wl_seat::WlSeat, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event {
            state.touch.available = capabilities
                .into_result()
                .unwrap()
                .contains(wl_seat::Capability::Touch);
        }
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.touch.events.push(match event {
            wl_touch::Event::Down { id, surface, .. } => {
                let surface = surface.id().protocol_id();
                assert_eq!(
                    state.touch.active.insert(id, surface),
                    None,
                    "touch ID collision across devices"
                );
                Event::Down(id, surface)
            }
            wl_touch::Event::Up { id, .. } => {
                assert!(state.touch.active.remove(&id).is_some());
                Event::Up(id)
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                assert!(state.touch.active.contains_key(&id));
                Event::Motion(id, x, y)
            }
            wl_touch::Event::Frame => Event::Frame,
            wl_touch::Event::Cancel => {
                state.touch.active.clear();
                Event::Cancel
            }
            _ => unreachable!(),
        });
    }
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    pid: u32,
    target: u32,
) {
    use gestures::{VirtualDevice, open_by};
    queue.roundtrip(state).unwrap();
    assert!(!state.touch.available);
    let original_pointer = state.pointer_position;
    let mut first = VirtualDevice::new(connection, queue, state, pid, true);
    until(connection, queue, state, |state| state.touch.available);
    let touch = state.seat.as_ref().unwrap().get_touch(qh, ());
    queue.roundtrip(state).unwrap();
    first.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1 && matches!(state.touch.events.last(), Some(Event::Frame))
    });
    let first_slot = *state.touch.active.keys().next().unwrap();
    assert_eq!(state.touch.active[&first_slot], target);
    assert!(state.touch.events.iter().any(
        |event| matches!(event, Event::Down(id, surface) if *id == first_slot && *surface == target)
    ));
    first.send(b'M');
    until(connection, queue, state, |state| {
        state.touch.events.iter().any(|event| matches!(event, Event::Motion(id, x, y) if *id == first_slot && *x > 64. && *y > 64.))
    });
    let mut second = VirtualDevice::new(connection, queue, state, pid, true);
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 2 && matches!(state.touch.events.last(), Some(Event::Frame))
    });
    let second_slot = *state
        .touch
        .active
        .keys()
        .find(|slot| **slot != first_slot)
        .unwrap();
    assert_eq!(state.touch.active[&second_slot], target);
    let old_device = first.device;
    drop(first);
    until(connection, queue, state, |state| {
        !open_by(pid, old_device) && !state.touch.active.contains_key(&first_slot)
    });
    assert!(state.touch.available);
    // wl_touch.cancel terminates the entire client sequence, across devices.
    assert!(state.touch.active.is_empty(), "{:?}", state.touch.events);
    assert!(
        state
            .touch
            .events
            .iter()
            .any(|event| matches!(event, Event::Cancel))
    );
    state.touch.events.clear();
    second.send(b'M');
    second.send(b'U');
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1 && matches!(state.touch.events.last(), Some(Event::Frame))
    });
    let resumed_slot = *state.touch.active.keys().next().unwrap();
    assert_eq!(state.touch.active[&resumed_slot], target);
    second.send(b'M');
    until(connection, queue, state, |state| {
        state
            .touch
            .events
            .iter()
            .any(|event| matches!(event, Event::Motion(id, _, _) if *id == resumed_slot))
    });
    second.send(b'U');
    until(connection, queue, state, |state| {
        state.touch.active.is_empty() && matches!(state.touch.events.last(), Some(Event::Frame))
    });
    assert!(
        state
            .touch
            .events
            .iter()
            .any(|event| matches!(event, Event::Up(id) if *id == resumed_slot))
    );
    let last_device = second.device;
    drop(second);
    until(connection, queue, state, |state| {
        !open_by(pid, last_device) && !state.touch.available && state.touch.active.is_empty()
    });
    assert_eq!(state.pointer_position, original_pointer);
    assert_eq!(state.pointer_surface, Some(target));
    assert_eq!(state.focus, Some(target));
    touch.release();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: two real uinput/libinput touchscreens preserve touch IDs and captured targets; removal cancels the client sequence, the remaining device starts fresh, and the final device withdraws Touch capability"
    );
}
