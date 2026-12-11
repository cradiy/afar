use std::fmt;

use smithay::reexports::drm::control::{connector, crtc};

use super::{DrmConnector, DrmOutputSnapshot, DrmProbe};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrtcAssignment {
    pub connector: connector::Handle,
    pub crtc: crtc::Handle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrtcUnavailableReason {
    Missing,
    NotConnected(connector::State),
    NoModes,
    NoCrtc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrtcUnavailable {
    pub connector: connector::Handle,
    pub reason: CrtcUnavailableReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrtcPlanError {
    DuplicateConnector(connector::Handle),
    PreviousDevice,
}

impl fmt::Display for CrtcPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateConnector(handle) => {
                write!(f, "connector {handle:?} was requested twice")
            }
            Self::PreviousDevice => {
                f.write_str("previous CRTC plan belongs to a different device instance")
            }
        }
    }
}

impl std::error::Error for CrtcPlanError {}

/// A candidate mapping for independent outputs, bound to one open device
/// instance. Connector masks do not prove that modes, planes, encoders or
/// bandwidth are jointly feasible; the backend must test the KMS configuration.
#[derive(Debug, Clone)]
pub struct CrtcPlan {
    probe: DrmProbe,
    assignments: Vec<CrtcAssignment>,
    unavailable: Vec<CrtcUnavailable>,
}

impl CrtcPlan {
    pub fn probe(&self) -> &DrmProbe {
        &self.probe
    }

    pub fn assignments(&self) -> &[CrtcAssignment] {
        &self.assignments
    }

    pub fn unavailable(&self) -> &[CrtcUnavailable] {
        &self.unavailable
    }
}

impl DrmOutputSnapshot {
    /// Request order defines admission priority under resource pressure. Among
    /// mappings for the admitted connectors, minimize changes to the last
    /// applied plan, then changes from the kernel's current CRTCs. An uncommitted
    /// proposal must not replace the owner's last applied plan.
    pub fn plan_crtcs(
        &self,
        requested: &[connector::Handle],
        previous: Option<&CrtcPlan>,
    ) -> Result<CrtcPlan, CrtcPlanError> {
        self.plan_crtcs_excluding(requested, previous, &[])
    }

    /// Plan CRTC assignments while keeping `excluded_crtcs` (for example CRTCs
    /// currently held by active DRM leases) unavailable to desktop outputs.
    pub fn plan_crtcs_excluding(
        &self,
        requested: &[connector::Handle],
        previous: Option<&CrtcPlan>,
        excluded_crtcs: &[crtc::Handle],
    ) -> Result<CrtcPlan, CrtcPlanError> {
        if previous.is_some_and(|plan| plan.probe != self.probe) {
            return Err(CrtcPlanError::PreviousDevice);
        }
        let (assignments, unavailable) = plan(
            &self.connectors,
            requested,
            previous.map_or(&[], |plan| plan.assignments.as_slice()),
            excluded_crtcs,
        )?;
        Ok(CrtcPlan {
            probe: self.probe.clone(),
            assignments,
            unavailable,
        })
    }
}

fn plan(
    connectors: &[DrmConnector],
    requested: &[connector::Handle],
    previous: &[CrtcAssignment],
    excluded_crtcs: &[crtc::Handle],
) -> Result<(Vec<CrtcAssignment>, Vec<CrtcUnavailable>), CrtcPlanError> {
    let mut eligible = Vec::new();
    let mut reasons = vec![None; requested.len()];
    for (index, handle) in requested.iter().enumerate() {
        if requested[..index].contains(handle) {
            return Err(CrtcPlanError::DuplicateConnector(*handle));
        }
        match connectors
            .iter()
            .find(|connector| connector.handle == *handle)
        {
            None => reasons[index] = Some(CrtcUnavailableReason::Missing),
            Some(connector) if connector.state != connector::State::Connected => {
                reasons[index] = Some(CrtcUnavailableReason::NotConnected(connector.state));
            }
            Some(connector) if connector.modes.is_empty() => {
                reasons[index] = Some(CrtcUnavailableReason::NoModes);
            }
            Some(connector) => eligible.push((index, connector)),
        }
    }
    let candidates: Vec<_> = eligible.iter().map(|(_, connector)| *connector).collect();
    let matched = allocate(&candidates, previous, excluded_crtcs);
    let mut assignments = Vec::new();
    for ((index, connector), assigned) in eligible.iter().zip(matched) {
        match assigned {
            Some(crtc) => assignments.push(CrtcAssignment {
                connector: connector.handle,
                crtc,
            }),
            None => reasons[*index] = Some(CrtcUnavailableReason::NoCrtc),
        }
    }
    let unavailable = requested
        .iter()
        .zip(reasons)
        .filter_map(|(handle, reason)| {
            reason.map(|reason| CrtcUnavailable {
                connector: *handle,
                reason,
            })
        })
        .collect();
    Ok((assignments, unavailable))
}

fn allocate(
    eligible: &[&DrmConnector],
    previous: &[CrtcAssignment],
    excluded_crtcs: &[crtc::Handle],
) -> Vec<Option<crtc::Handle>> {
    let mut crtcs: Vec<_> = eligible
        .iter()
        .flat_map(|connector| connector.possible_crtcs.iter().copied())
        .filter(|crtc| !excluded_crtcs.contains(crtc))
        .collect();
    crtcs.sort_unstable_by_key(|handle| u32::from(*handle));
    crtcs.dedup();
    let costs: Vec<Vec<_>> = eligible
        .iter()
        .map(|connector| {
            let old = previous
                .iter()
                .find(|assignment| assignment.connector == connector.handle)
                .map(|assignment| assignment.crtc);
            crtcs
                .iter()
                .map(|crtc| {
                    connector.possible_crtcs.contains(crtc).then(|| {
                        i64::from(old.is_some_and(|old| old != *crtc)) * (eligible.len() as i64 + 1)
                            + i64::from(
                                connector
                                    .current_crtc
                                    .is_some_and(|current| current != *crtc),
                            )
                    })
                })
                .collect()
        })
        .collect();
    minimum_cost_matching(&costs, crtcs.len())
        .into_iter()
        .map(|assigned| assigned.map(|index| crtcs[index]))
        .collect()
}

fn minimum_cost_matching(costs: &[Vec<Option<i64>>], right_count: usize) -> Vec<Option<usize>> {
    let mut assigned = vec![None; costs.len()];
    let mut owners: Vec<Option<usize>> = vec![None; right_count];
    for root in 0..costs.len() {
        let mut left_distance = vec![None; costs.len()];
        let mut right_distance = vec![None; right_count];
        let mut predecessor = vec![None; right_count];
        left_distance[root] = Some(0);
        // Reverse edges remove the old assignment cost. Bellman-Ford handles
        // those negative edges; each preceding matching is already minimum-cost,
        // so its residual graph has no negative cycle.
        for _ in 0..costs.len() + right_count {
            let mut changed = false;
            for (left, row) in costs.iter().enumerate() {
                let Some(distance) = left_distance[left] else {
                    continue;
                };
                for (right, cost) in row.iter().enumerate() {
                    if assigned[left] == Some(right) {
                        continue;
                    }
                    if let Some(cost) = cost {
                        let candidate = distance + cost;
                        if right_distance[right].is_none_or(|old| candidate < old) {
                            right_distance[right] = Some(candidate);
                            predecessor[right] = Some(left);
                            changed = true;
                        }
                    }
                }
            }
            for (right, owner) in owners.iter().enumerate() {
                if let (Some(left), Some(distance)) = (*owner, right_distance[right]) {
                    let candidate = distance - costs[left][right].unwrap();
                    if left_distance[left].is_none_or(|old| candidate < old) {
                        left_distance[left] = Some(candidate);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let target = (0..right_count)
            .filter(|right| owners[*right].is_none())
            .filter_map(|right| right_distance[right].map(|distance| (distance, right)))
            .min();
        let Some((_, mut right)) = target else {
            continue;
        };
        loop {
            let left = predecessor[right].unwrap();
            let old = assigned[left].replace(right);
            owners[right] = Some(left);
            match old {
                Some(previous) => {
                    owners[previous] = None;
                    right = previous;
                }
                None => break,
            }
        }
    }
    assigned
}

#[cfg(test)]
mod tests;
