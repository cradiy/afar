use super::*;
use wayland_protocols::wp::{
    keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1 as inhibition,
        zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
    },
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1 as confined, zwp_locked_pointer_v1 as locked,
        zwp_pointer_constraints_v1 as constraints,
    },
};

#[derive(Default)]
pub(super) struct Capture {
    pub constraints: Option<constraints::ZwpPointerConstraintsV1>,
    pub inhibit: Option<inhibition::ZwpKeyboardShortcutsInhibitManagerV1>,
    locked: bool,
    lock_events: usize,
    confined: bool,
    inhibited: bool,
}
delegate_noop!(Probe: constraints::ZwpPointerConstraintsV1);
delegate_noop!(Probe: wayland_client::protocol::wl_region::WlRegion);
delegate_noop!(Probe: inhibition::ZwpKeyboardShortcutsInhibitManagerV1);
impl Dispatch<locked::ZwpLockedPointerV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &locked::ZwpLockedPointerV1,
        event: locked::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.capture.locked = match event {
            locked::Event::Locked => true,
            locked::Event::Unlocked => false,
            _ => unreachable!(),
        };
        state.capture.lock_events += 1;
    }
}
impl Dispatch<confined::ZwpConfinedPointerV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &confined::ZwpConfinedPointerV1,
        event: confined::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.capture.confined = match event {
            confined::Event::Confined => true,
            confined::Event::Unconfined => false,
            _ => unreachable!(),
        };
    }
}
impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.capture.inhibited = match event {
            inhibitor::Event::Active => true,
            inhibitor::Event::Inactive => false,
            _ => unreachable!(),
        };
    }
}

fn lock(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<Probe>,
) -> locked::ZwpLockedPointerV1 {
    let before = state.capture.lock_events;
    let lock = state.capture.constraints.as_ref().unwrap().lock_pointer(
        surface,
        state.pointer.as_ref().unwrap(),
        None,
        constraints::Lifetime::Persistent,
        qh,
        (),
    );
    until(connection, queue, state, |state| {
        state.capture.lock_events > before && state.capture.locked
    });
    lock
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<Probe>,
) {
    let locked = lock(connection, queue, state, surface, qh);
    let position = state.pointer_position.unwrap();
    let motions = state.pointer_motions;
    let relative = state.relative_motions.len();
    marker("POINTER_LOCK_MOTION");
    until(connection, queue, state, |state| {
        state.relative_motions.len() > relative
    });
    assert_eq!(state.pointer_position, Some(position));
    assert_eq!(state.pointer_motions, motions);

    locked.set_cursor_position_hint(8., 9.);
    surface.commit();
    queue.roundtrip(state).unwrap();
    locked.set_cursor_position_hint(20., 20.);
    locked.destroy();
    until(connection, queue, state, |state| {
        state.pointer_position == Some((8., 9.))
    });
    assert_eq!(
        state.relative_motions.len(),
        relative + 1,
        "cursor hints cannot invent relative device motion"
    );

    let locked = lock(connection, queue, state, surface, qh);
    let inhibition = state.capture.inhibit.as_ref().unwrap().inhibit_shortcuts(
        surface,
        state.seat.as_ref().unwrap(),
        qh,
        (),
    );
    until(connection, queue, state, |state| state.capture.inhibited);
    marker("POINTER_LOCK_ESCAPE");
    until(connection, queue, state, |state| !state.capture.locked);
    let notifications = state.capture.lock_events;
    surface.commit();
    queue.roundtrip(state).unwrap();
    assert_eq!(
        state.capture.lock_events, notifications,
        "manual release must prevent immediate recapture"
    );
    locked.destroy();
    inhibition.destroy();
    queue.roundtrip(state).unwrap();
    let focus_changes = state.focus_changes;
    marker("POINTER_CAPTURE_REARM");
    until(connection, queue, state, |state| {
        state.focus_changes >= focus_changes + 2 && state.focus == Some(surface.id().protocol_id())
    });

    let region = state.compositor.as_ref().unwrap().create_region(qh, ());
    region.add(1, 1, 16, 16);
    let confined = state.capture.constraints.as_ref().unwrap().confine_pointer(
        surface,
        state.pointer.as_ref().unwrap(),
        Some(&region),
        constraints::Lifetime::Persistent,
        qh,
        (),
    );
    region.destroy();
    until(connection, queue, state, |state| state.capture.confined);
    let relative = state.relative_motions.len();
    marker("POINTER_CONFINED_MOTION");
    until(connection, queue, state, |state| {
        state.relative_motions.len() > relative
    });
    let (x, y) = state.pointer_position.unwrap();
    assert!(
        (1.0..17.0).contains(&x) && (1.0..17.0).contains(&y),
        "confined client position escaped its region: ({x}, {y})"
    );
    confined.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: pointer lock, committed cursor hint, inhibited release shortcut and confinement passed"
    );
}
