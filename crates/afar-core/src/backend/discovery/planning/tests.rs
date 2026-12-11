use smithay::{
    backend::drm::DrmNode,
    reexports::{calloop::EventLoop, drm::control},
};
use std::time::{Duration, Instant};

use super::*;
use crate::backend::DrmOutputSource;

fn connector(id: u32, crtcs: &[u32], current: Option<u32>) -> DrmConnector {
    DrmConnector {
        handle: control::from_u32(id).unwrap(),
        name: format!("DP-{id}"),
        interface: connector::Interface::DisplayPort,
        state: connector::State::Connected,
        non_desktop: false,
        physical_size: None,
        subpixel: connector::SubPixel::Unknown,
        modes: Vec::new(),
        possible_crtcs: crtcs
            .iter()
            .map(|id| control::from_u32(*id).unwrap())
            .collect(),
        current_crtc: current.and_then(control::from_u32),
    }
}

fn handles(ids: &[Option<u32>]) -> Vec<Option<crtc::Handle>> {
    ids.iter()
        .map(|id| id.and_then(control::from_u32))
        .collect()
}

#[test]
fn augmenting_paths_admit_requested_outputs_in_priority_order() {
    let first = connector(1, &[10, 20], None);
    let second = connector(2, &[10], None);
    let third = connector(3, &[20], None);
    assert_eq!(
        allocate(&[&first, &second], &[], &[]),
        handles(&[Some(20), Some(10)])
    );
    assert_eq!(
        allocate(&[&first, &second, &third], &[], &[]),
        handles(&[Some(20), Some(10), None])
    );
    assert_eq!(
        allocate(&[&third, &second, &first], &[], &[]),
        handles(&[Some(20), Some(10), None])
    );
}

#[test]
fn applied_assignments_override_kernel_preferences_and_expire_with_capabilities() {
    let mut first = connector(1, &[10, 20], Some(20));
    let second = connector(2, &[10, 20], Some(10));
    let previous = [
        CrtcAssignment {
            connector: first.handle,
            crtc: control::from_u32(10).unwrap(),
        },
        CrtcAssignment {
            connector: second.handle,
            crtc: control::from_u32(20).unwrap(),
        },
    ];
    assert_eq!(
        allocate(&[&first, &second], &[], &[]),
        handles(&[Some(20), Some(10)])
    );
    assert_eq!(
        allocate(&[&first, &second], &previous, &[]),
        handles(&[Some(10), Some(20)])
    );
    first.possible_crtcs = vec![control::from_u32(20).unwrap()];
    assert_eq!(
        allocate(&[&first], &previous, &[]),
        handles(&[Some(20)]),
        "a stale mapping must not reserve an incompatible CRTC or one belonging to a removed output"
    );
}

#[test]
fn resource_contention_moves_the_fewest_existing_outputs() {
    let first = connector(1, &[10, 20, 30], Some(10));
    let second = connector(2, &[20, 40], Some(20));
    let third = connector(3, &[30, 40], None);
    let fourth = connector(4, &[10], None);
    let previous = [
        CrtcAssignment {
            connector: first.handle,
            crtc: control::from_u32(10).unwrap(),
        },
        CrtcAssignment {
            connector: second.handle,
            crtc: control::from_u32(20).unwrap(),
        },
    ];
    assert_eq!(
        allocate(&[&first, &second, &third, &fourth], &previous, &[]),
        handles(&[Some(30), Some(20), Some(40), Some(10)]),
        "a longer augmenting path may preserve more already applied assignments"
    );
}

#[test]
fn leased_crtcs_are_excluded_from_desktop_crtc_planning() {
    let first = connector(1, &[10, 20], Some(10));
    let second = connector(2, &[10], Some(10));
    let leased = [control::from_u32(10).unwrap()];
    assert_eq!(
        allocate(&[&first, &second], &[], &leased),
        handles(&[Some(20), None]),
        "desktop planning must never assign a CRTC reserved by an active DRM lease"
    );
}

#[test]
fn unavailable_outputs_are_reported_without_fabricating_modes_or_resources() {
    let mut disconnected = connector(1, &[10], None);
    disconnected.state = connector::State::Disconnected;
    let waiting_edid = connector(2, &[10], None);
    let unknown = control::from_u32(99).unwrap();
    let requested = [disconnected.handle, unknown, waiting_edid.handle];
    let (assigned, unavailable) =
        plan(&[disconnected, waiting_edid], &requested, &[], &[]).unwrap();
    assert!(assigned.is_empty());
    assert_eq!(
        unavailable,
        vec![
            CrtcUnavailable {
                connector: requested[0],
                reason: CrtcUnavailableReason::NotConnected(connector::State::Disconnected)
            },
            CrtcUnavailable {
                connector: requested[1],
                reason: CrtcUnavailableReason::Missing
            },
            CrtcUnavailable {
                connector: requested[2],
                reason: CrtcUnavailableReason::NoModes
            },
        ]
    );
    assert!(
        matches!(plan(&[], &[unknown, unknown], &[], &[]), Err(CrtcPlanError::DuplicateConnector(id)) if id == unknown)
    );
}

// Enumerate complete assignments independently of the augmenting-path solver.
// The objective admits the largest set, breaks admission ties by request order,
// then minimizes its assignment cost.
fn exhaustive(costs: &[Vec<Option<i64>>], left: usize, used: u32) -> (usize, u32, i64) {
    if left == costs.len() {
        return (0, 0, 0);
    }
    let mut best = exhaustive(costs, left + 1, used);
    for (right, cost) in costs[left].iter().enumerate() {
        if let Some(cost) = cost
            && used & (1 << right) == 0
        {
            let tail = exhaustive(costs, left + 1, used | (1 << right));
            best = best.max((
                tail.0 + 1,
                tail.1 | (1 << (costs.len() - left - 1)),
                tail.2 - cost,
            ));
        }
    }
    best
}

#[test]
fn matching_agrees_with_exhaustive_assignment_for_all_three_output_graphs() {
    for mut pattern in 0..3usize.pow(9) {
        let mut costs = vec![vec![None; 3]; 3];
        for row in &mut costs {
            for cost in row {
                *cost = match pattern % 3 {
                    0 => None,
                    1 => Some(0),
                    _ => Some(1),
                };
                pattern /= 3;
            }
        }
        let assigned = minimum_cost_matching(&costs, 3);
        let mut actual = (0, 0, 0);
        let mut used = 0;
        for (left, right) in assigned.iter().enumerate() {
            if let Some(right) = right {
                assert_eq!(used & (1 << right), 0, "CRTC must have one owner");
                used |= 1 << right;
                actual.0 += 1;
                actual.1 |= 1 << (costs.len() - left - 1);
                actual.2 -= costs[left][*right].expect("assigned edge must be compatible");
            }
        }
        assert_eq!(actual, exhaustive(&costs, 0, 0), "{costs:?}: {assigned:?}");
    }
}

#[test]
fn plans_cannot_cross_device_instances_even_when_kernel_ids_are_reused() {
    let node = DrmNode::from_dev_id(rustix::fs::makedev(226, 0)).unwrap();
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut probes = Vec::new();
    for _ in 0..2 {
        let (probe, source) = DrmOutputSource::spawn(node, |_| Ok(Vec::new())).unwrap();
        probes.push(probe);
        event_loop
            .handle()
            .insert_source(source, |event, snapshot, snapshots: &mut Vec<_>| {
                assert!(matches!(event, super::super::DrmOutputEvent::Updated(_)));
                snapshots.push(snapshot.clone());
            })
            .unwrap();
    }
    let mut snapshots: Vec<DrmOutputSnapshot> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while snapshots.len() < 2 {
        assert!(Instant::now() < deadline);
        event_loop
            .dispatch(Duration::from_millis(20), &mut snapshots)
            .unwrap();
    }
    let previous = snapshots[0].plan_crtcs(&[], None).unwrap();
    assert!(
        snapshots[0]
            .clone()
            .plan_crtcs(&[], Some(&previous))
            .is_ok()
    );
    assert!(matches!(
        snapshots[1].plan_crtcs(&[], Some(&previous)),
        Err(CrtcPlanError::PreviousDevice)
    ));
    for probe in probes {
        probe.stop();
    }
}
