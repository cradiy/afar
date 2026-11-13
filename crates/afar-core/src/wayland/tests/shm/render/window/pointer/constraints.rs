use super::*;
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsState, with_pointer_constraint,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};

mod runtime;

type Manager = zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
type Managers = Arc<Mutex<Option<Manager>>>;
impl Dispatch<wl_registry::WlRegistry, Managers> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        managers: &Managers,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_pointer_constraints_v1"
        {
            assert_eq!(version, 1);
            *managers.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);
delegate_noop!(Probe: ignore zwp_locked_pointer_v1::ZwpLockedPointerV1);
delegate_noop!(Probe: ignore zwp_confined_pointer_v1::ZwpConfinedPointerV1);

pub(super) fn manager(client: &mut TestClient, server: &mut WaylandServer) -> Manager {
    let managers = Managers::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), managers.clone());
    client.sync(server);
    managers.lock().unwrap().clone().unwrap()
}

#[test]
fn constraint_regions_and_cursor_hints_follow_the_child_commit_not_later_pending_requests() {
    let mut server = WaylandServer::new().unwrap();
    let _global = PointerConstraintsState::new::<State>(&server.display.handle());
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let (pointer, _) = bind(&mut client, &mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let _subsurface = client.subsurface(&child, &parent);
    let locked = manager.lock_pointer(
        &child,
        &pointer,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    let first = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    first.add(1, 1, 2, 2);
    locked.set_region(Some(&first));
    locked.set_cursor_position_hint(1.5, 2.5);
    child.commit();
    client.sync(&mut server);
    let surface = client.server_surface(&server, &child);
    assert!(with_pointer_constraint(
        &surface,
        &server.state.pointer,
        |constraint| { constraint.unwrap().region().is_none() }
    ));
    let later = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    later.add(8, 8, 2, 2);
    locked.set_region(Some(&later));
    locked.set_cursor_position_hint(8.5, 9.5);
    parent.commit();
    client.sync(&mut server);
    let applied = with_pointer_constraint(&surface, &server.state.pointer, |constraint| {
        let constraint = constraint.unwrap();
        let PointerConstraint::Locked(locked) = &*constraint else {
            unreachable!()
        };
        (
            constraint.region().unwrap().contains((1, 1)),
            constraint.region().unwrap().contains((8, 8)),
            locked.cursor_position_hint(),
        )
    });
    assert_eq!(applied, (true, false, Some((1.5, 2.5).into())));
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let applied = with_pointer_constraint(&surface, &server.state.pointer, |constraint| {
        let constraint = constraint.unwrap();
        let PointerConstraint::Locked(locked) = &*constraint else {
            unreachable!()
        };
        (
            constraint.region().unwrap().contains((8, 8)),
            locked.cursor_position_hint(),
        )
    });
    assert_eq!(applied, (true, Some((8.5, 9.5).into())));
    locked.set_region(None);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert!(with_pointer_constraint(
        &surface,
        &server.state.pointer,
        |constraint| { constraint.unwrap().region().is_none() }
    ));
}

#[test]
fn destroying_a_defunct_oneshot_constraint_cannot_remove_its_replacement() {
    let mut server = WaylandServer::new().unwrap();
    let _global = PointerConstraintsState::new::<State>(&server.display.handle());
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let (pointer, _) = bind(&mut client, &mut server);
    let surface = client.create_surface();
    let old = manager.lock_pointer(
        &surface,
        &pointer,
        None,
        zwp_pointer_constraints_v1::Lifetime::Oneshot,
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    let target = client.server_surface(&server, &surface);
    with_pointer_constraint(&target, &server.state.pointer, |constraint| {
        let constraint = constraint.unwrap();
        constraint.activate();
        constraint.deactivate();
    });
    let _replacement = manager.confine_pointer(
        &surface,
        &pointer,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    let stale_region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    stale_region.add(8, 8, 2, 2);
    old.set_region(Some(&stale_region));
    old.set_cursor_position_hint(8.5, 9.5);
    surface.commit();
    client.sync(&mut server);
    assert!(with_pointer_constraint(
        &target,
        &server.state.pointer,
        |constraint| { constraint.unwrap().region().is_none() }
    ));
    old.destroy();
    client.sync(&mut server);
    assert!(with_pointer_constraint(
        &target,
        &server.state.pointer,
        |constraint| { matches!(constraint.as_deref(), Some(PointerConstraint::Confined(_))) }
    ));
}
