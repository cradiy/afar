use super::*;
use wayland_client::protocol::wl_touch;

#[derive(Debug)]
enum Event {
    Down(i32, u32, u32, f64, f64),
    Motion(i32, f64, f64),
    Up(i32),
    Frame,
    Cancel,
}
#[derive(Default)]
pub(super) struct Touch {
    available: bool,
    pub active: HashMap<i32, u32>,
    events: Vec<Event>,
    configuring: Option<u32>,
    configuration: Option<(i32, i32, bool)>,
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
            wl_touch::Event::Down {
                id,
                surface,
                serial,
                x,
                y,
                ..
            } => {
                let surface = surface.id().protocol_id();
                assert_eq!(
                    state.touch.active.insert(id, surface),
                    None,
                    "touch ID collision across devices"
                );
                Event::Down(id, surface, serial, x, y)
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
    window: (
        &wl_surface::WlSurface,
        &xdg_toplevel::XdgToplevel,
        &wl_surface::WlSurface,
    ),
) {
    let (surface, toplevel, drop_target) = window;
    let target = surface.id().protocol_id();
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
        |event| matches!(event, Event::Down(id, surface, serial, x, y) if *id == first_slot && *surface == target)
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
    state.touch.configuring = Some(toplevel.id().protocol_id());
    state.touch.configuration = None;
    state.touch.events.clear();
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
    });
    let serial = touch_serial(state);
    toplevel.resize(
        state.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    until(connection, queue, state, |state| {
        state.touch.active.is_empty()
            && state
                .touch
                .configuration
                .is_some_and(|(_, _, resizing)| resizing)
    });
    second.send(b'M');
    until(connection, queue, state, |state| {
        state
            .touch
            .configuration
            .is_some_and(|(w, h, resizing)| w > 64 && h > 64 && resizing)
    });
    second.send(b'R');
    until(connection, queue, state, |state| {
        state.touch.configuration == Some((64, 64, true))
    });
    second.send(b'U');
    until(connection, queue, state, |state| {
        state.touch.configuration == Some((64, 64, false))
    });
    surface.commit();
    queue.roundtrip(state).unwrap();
    state.touch.events.clear();
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
    });
    toplevel._move(state.seat.as_ref().unwrap(), touch_serial(state));
    until(connection, queue, state, |state| {
        state.touch.active.is_empty()
    });
    second.send(b'M');
    until(connection, queue, state, |state| {
        state.pointer_surface != Some(target)
    });
    second.send(b'R');
    until(connection, queue, state, |state| {
        state.pointer_surface == Some(target)
    });
    second.send(b'U');
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
    });
    second.send(b'U');
    until(connection, queue, state, |state| {
        state.touch.active.is_empty() && matches!(state.touch.events.last(), Some(Event::Frame))
    });
    state.touch.configuring = None;
    println!(
        "native session: physical touch resize completes configure/ack/commit; touch move updates stationary pointer hit testing and restores fresh client delivery on release"
    );
    let key_count = state
        .keys
        .iter()
        .filter(|key| **key == (target, 18))
        .count();
    marker("TOUCH_EDGE_PLACE");
    until(connection, queue, state, |state| {
        state
            .keys
            .iter()
            .filter(|key| **key == (target, 18))
            .count()
            > key_count
    });
    assert_ne!(state.pointer_surface, Some(target));
    state.touch.events.clear();
    second.send(b'E');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
    });
    let (x, y) = state
        .touch
        .events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Down(_, surface, _, x, y) if *surface == target => Some((*x, *y)),
            _ => None,
        })
        .unwrap();
    assert!(
        x > 63. && x < 64. && y > 63. && y < 64.,
        "output edge escaped its visible surface: ({x}, {y})"
    );
    toplevel._move(state.seat.as_ref().unwrap(), touch_serial(state));
    until(connection, queue, state, |state| {
        state.touch.active.is_empty()
    });
    second.send(b'C');
    until(connection, queue, state, |state| {
        state.pointer_surface == Some(target)
    });
    second.send(b'U');
    println!(
        "native session: the touchscreen's physical maximum reaches the last visible pixels, remains inside wl_fixed coordinates and can initiate a window move"
    );
    second.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
    });
    dnd::run(
        connection,
        queue,
        state,
        qh,
        &mut second,
        (surface, drop_target),
        touch_serial(state),
    );
    second.send(b'D');
    until(connection, queue, state, |s| s.touch.active.len() == 1);
    let serial = touch_serial(state);
    dnd::touch_toplevel_drag(
        connection,
        queue,
        state,
        qh,
        &mut second,
        (surface, toplevel),
        serial,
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

fn touch_serial(state: &Probe) -> u32 {
    state
        .touch
        .events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Down(_, _, serial, ..) => Some(*serial),
            _ => None,
        })
        .unwrap()
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Probe {
    fn event(
        state: &mut Self,
        toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::ConfigureBounds { width, height } = event {
            state
                .window_bounds
                .insert(toplevel.id().protocol_id(), (width, height));
            return;
        }
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            assert!(
                state
                    .window_bounds
                    .contains_key(&toplevel.id().protocol_id()),
                "toplevel configure arrived before its bounds"
            );
            let suspended =
                states.as_chunks::<4>().0.iter().any(|bytes| {
                    u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Suspended as u32
                });
            state
                .suspensions
                .entry(toplevel.id().protocol_id())
                .or_default()
                .push(suspended);
            let resizing =
                states.as_chunks::<4>().0.iter().any(|bytes| {
                    u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Resizing as u32
                });
            state
                .window_configurations
                .insert(toplevel.id().protocol_id(), (width, height, resizing));
            state
                .resize_history
                .push((toplevel.id().protocol_id(), width));
            if state.touch.configuring == Some(toplevel.id().protocol_id()) {
                state.touch.configuration = Some((width, height, resizing));
            }
        }
    }
}

pub(super) fn headless_devices(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    pid: u32,
) -> (gestures::VirtualDevice, wl_touch::WlTouch) {
    assert!(!state.touch.available);
    let removed = gestures::VirtualDevice::new(connection, queue, state, pid, true);
    until(connection, queue, state, |state| state.touch.available);
    let survivor = gestures::VirtualDevice::new(connection, queue, state, pid, true);
    let device = removed.device;
    drop(removed);
    until(connection, queue, state, |_| {
        !gestures::open_by(pid, device)
    });
    assert!(state.touch.available);
    let touch = state.seat.as_ref().unwrap().get_touch(qh, ());
    queue.roundtrip(state).unwrap();
    (survivor, touch)
}

pub(super) fn available(state: &Probe) -> bool {
    state.touch.available
}
